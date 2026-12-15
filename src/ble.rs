//! Pure native Windows WinRT Bluetooth Low Energy driver for ELK-BLEDOM / Lotus Lantern strips.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::GUID;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattCommunicationStatus, GattDeviceService, GattWriteOption,
};
use windows::Devices::Bluetooth::{
    BluetoothAddressType, BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataWriter;

use crate::model::ScannedDevice;
use crate::protocol::{
    cmd_brightness, cmd_color, cmd_power, format_mac, is_lotus_name, parse_mac, ChannelOrder,
    CHAR_FFF3, SERVICE_FFF0,
};

pub struct BleConnection {
    pub rgb_order: ChannelOrder,
    device: BluetoothLEDevice,
    _service: GattDeviceService,
    write_char: GattCharacteristic,
    last_stream_write: Option<Instant>,
}

impl Drop for BleConnection {
    fn drop(&mut self) {
        let _ = self._service.Close();
        let _ = self.device.Close();
    }
}

impl BleConnection {
    pub fn connect(address: &str, rgb_order: ChannelOrder) -> Result<Self, String> {
        let mac = parse_mac(address).ok_or_else(|| format!("Invalid MAC: {}", address))?;

        // Try direct connect first (fast when Windows already cached the device)
        if let Ok(conn) = Self::connect_with_type(mac, address, rgb_order, None) {
            return Ok(conn);
        }

        // Cold-boot fallback: listen briefly for one advertisement to populate Windows BLE cache & address type
        let addr_type = sniff_address_type(mac, Duration::from_millis(3200));
        Self::connect_with_type(mac, address, rgb_order, addr_type)
    }

    fn connect_with_type(
        mac: u64,
        _address: &str,
        rgb_order: ChannelOrder,
        addr_type: Option<BluetoothAddressType>,
    ) -> Result<Self, String> {
        let device = match addr_type {
            Some(at) => BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(mac, at)
                .map_err(|e| format!("BLE open failed: {}", e))?
                .get()
                .map_err(|e| format!("BLE connect failed: {}", e))?,
            None => BluetoothLEDevice::FromBluetoothAddressAsync(mac)
                .map_err(|e| format!("BLE open failed: {}", e))?
                .get()
                .map_err(|e| format!("BLE connect failed: {}", e))?,
        };

        let svc_uuid = GUID::from_u128(SERVICE_FFF0);
        let svc_res = match device
            .GetGattServicesForUuidWithCacheModeAsync(svc_uuid, BluetoothCacheMode::Uncached)
            .and_then(|op| op.get())
        {
            Ok(r) => r,
            Err(e) => {
                let _ = device.Close();
                return Err(format!("GATT services failed: {}", e));
            }
        };

        if svc_res.Status().unwrap_or(GattCommunicationStatus::Unreachable)
            != GattCommunicationStatus::Success
        {
            let _ = device.Close();
            return Err("Device unreachable (off or busy with phone)".to_string());
        }
        let services = match svc_res.Services() {
            Ok(s) if s.Size().unwrap_or(0) > 0 => s,
            _ => {
                let _ = device.Close();
                return Err("GATT service 0xFFF0 not found".to_string());
            }
        };
        let service = match services.GetAt(0) {
            Ok(s) => s,
            Err(e) => {
                let _ = device.Close();
                return Err(e.to_string());
            }
        };

        let ch_uuid = GUID::from_u128(CHAR_FFF3);
        let ch_res = match service
            .GetCharacteristicsForUuidWithCacheModeAsync(ch_uuid, BluetoothCacheMode::Uncached)
            .and_then(|op| op.get())
        {
            Ok(r) => r,
            Err(e) => {
                let _ = service.Close();
                let _ = device.Close();
                return Err(format!("GATT char failed: {}", e));
            }
        };

        if ch_res.Status().unwrap_or(GattCommunicationStatus::Unreachable)
            != GattCommunicationStatus::Success
        {
            let _ = service.Close();
            let _ = device.Close();
            return Err("GATT characteristic 0xFFF3 unreachable".to_string());
        }
        let chars = match ch_res.Characteristics() {
            Ok(c) if c.Size().unwrap_or(0) > 0 => c,
            _ => {
                let _ = service.Close();
                let _ = device.Close();
                return Err("GATT characteristic 0xFFF3 not found".to_string());
            }
        };
        let write_char = match chars.GetAt(0) {
            Ok(c) => c,
            Err(e) => {
                let _ = service.Close();
                let _ = device.Close();
                return Err(e.to_string());
            }
        };

        Ok(Self {
            rgb_order,
            device,
            _service: service,
            write_char,
            last_stream_write: None,
        })
    }

    pub fn is_connected(&self) -> bool {
        self.device
            .ConnectionStatus()
            .map(|s| s == BluetoothConnectionStatus::Connected)
            .unwrap_or(false)
    }

    pub fn write(&mut self, payload: &[u8], stream: bool) -> Result<bool, String> {
        if stream {
            if let Some(prev) = self.last_stream_write {
                if prev.elapsed() < Duration::from_millis(34) {
                    return Ok(false);
                }
            }
        }
        let writer = DataWriter::new().map_err(|e| e.to_string())?;
        writer.WriteBytes(payload).map_err(|e| e.to_string())?;
        let buf = writer.DetachBuffer().map_err(|e| e.to_string())?;
        let status = self
            .write_char
            .WriteValueWithOptionAsync(&buf, GattWriteOption::WriteWithoutResponse)
            .map_err(|e| e.to_string())?
            .get()
            .map_err(|e| e.to_string())?;

        if status != GattCommunicationStatus::Success {
            return Err(format!("GATT write failed: {:?}", status));
        }
        self.last_stream_write = Some(Instant::now());
        Ok(true)
    }

    pub fn close(self) {
        // Drop closes _service and device cleanly
    }
}

/// Briefly listens for a single BLE advertisement from `target_mac` to warm Windows' BLE cache
/// and determine its exact `BluetoothAddressType` (Public vs Random).
fn sniff_address_type(target_mac: u64, timeout: Duration) -> Option<BluetoothAddressType> {
    let watcher = BluetoothLEAdvertisementWatcher::new().ok()?;
    let _ = watcher.SetScanningMode(BluetoothLEScanningMode::Active);
    let found: Arc<Mutex<Option<BluetoothAddressType>>> = Arc::new(Mutex::new(None));
    let found_cb = found.clone();

    let handler = TypedEventHandler::<
        BluetoothLEAdvertisementWatcher,
        BluetoothLEAdvertisementReceivedEventArgs,
    >::new(move |_sender, args| {
        if let Some(args) = args.as_ref() {
            if args.BluetoothAddress().unwrap_or(0) == target_mac {
                let at = args
                    .BluetoothAddressType()
                    .unwrap_or(BluetoothAddressType::Public);
                if let Ok(mut g) = found_cb.lock() {
                    *g = Some(at);
                }
            }
        }
        Ok(())
    });

    let token = watcher.Received(&handler).ok()?;
    if watcher.Start().is_err() {
        let _ = watcher.RemoveReceived(token);
        return None;
    }

    let start = Instant::now();
    while start.elapsed() < timeout {
        if found.lock().map(|g| g.is_some()).unwrap_or(false) {
            break;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let _ = watcher.Stop();
    let _ = watcher.RemoveReceived(token);
    found.lock().ok().and_then(|g| *g)
}

/// Safe read-only Bluetooth LE scan (never writes to or connects to any discovered device).
pub fn scan_ble_devices(
    duration: Duration,
    stop_flag: &AtomicBool,
) -> Result<Vec<ScannedDevice>, String> {
    let watcher = BluetoothLEAdvertisementWatcher::new()
        .map_err(|e| format!("BLE watcher init failed: {}", e))?;
    let _ = watcher.SetScanningMode(BluetoothLEScanningMode::Active);

    #[derive(Clone)]
    struct AdvEntry {
        name: String,
        rssi: i16,
        has_fff0: bool,
    }

    let found: Arc<Mutex<HashMap<u64, AdvEntry>>> = Arc::new(Mutex::new(HashMap::new()));
    let found_cb = found.clone();
    let fff0_guid = GUID::from_u128(SERVICE_FFF0);

    let handler = TypedEventHandler::<
        BluetoothLEAdvertisementWatcher,
        BluetoothLEAdvertisementReceivedEventArgs,
    >::new(move |_sender, args| {
        if let Some(args) = args.as_ref() {
            let addr = args.BluetoothAddress().unwrap_or(0);
            if addr == 0 {
                return Ok(());
            }
            let rssi = args.RawSignalStrengthInDBm().unwrap_or(-100);
            let mut local_name = String::new();
            let mut has_fff0 = false;
            if let Ok(adv) = args.Advertisement() {
                if let Ok(name) = adv.LocalName() {
                    local_name = name.to_string().trim().to_string();
                }
                if let Ok(uuids) = adv.ServiceUuids() {
                    let count = uuids.Size().unwrap_or(0);
                    for i in 0..count {
                        if let Ok(u) = uuids.GetAt(i) {
                            if u == fff0_guid {
                                has_fff0 = true;
                            }
                        }
                    }
                }
            }
            if let Ok(mut map) = found_cb.lock() {
                map.entry(addr)
                    .and_modify(|e| {
                        if !local_name.is_empty() {
                            e.name = local_name.clone();
                        }
                        e.rssi = rssi;
                        e.has_fff0 |= has_fff0;
                    })
                    .or_insert(AdvEntry {
                        name: local_name,
                        rssi,
                        has_fff0,
                    });
            }
        }
        Ok(())
    });

    let token = watcher.Received(&handler).map_err(|e| e.to_string())?;
    if let Err(e) = watcher.Start() {
        let _ = watcher.RemoveReceived(token);
        return Err(format!("BLE scan start failed: {}", e));
    }

    let start = Instant::now();
    while start.elapsed() < duration && !stop_flag.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }

    let _ = watcher.Stop();
    let _ = watcher.RemoveReceived(token);

    let mut out = Vec::new();
    if let Ok(map) = found.lock() {
        for (addr, entry) in map.iter() {
            let is_lotus = entry.has_fff0 || is_lotus_name(&entry.name);
            if !is_lotus && entry.name.is_empty() {
                continue;
            }
            let mac_str = format_mac(*addr);
            out.push(ScannedDevice {
                address: mac_str,
                name: if entry.name.is_empty() {
                    "Unknown BLE".to_string()
                } else {
                    entry.name.clone()
                },
                rssi: entry.rssi,
                is_lotus,
            });
        }
    }

    out.sort_by(|a, b| b.is_lotus.cmp(&a.is_lotus).then(b.rssi.cmp(&a.rssi)));
    Ok(out)
}

/// Gently flashes a single strip dim blue for 1s and then turns it off (for unsaved devices).
pub fn identify_standalone(address: &str) -> Result<(), String> {
    let mut conn = BleConnection::connect(address, ChannelOrder::RGB)?;
    let _ = conn.write(&cmd_power(true), false);
    std::thread::sleep(Duration::from_millis(120));
    let _ = conn.write(&cmd_brightness(24), false);
    std::thread::sleep(Duration::from_millis(120));
    let _ = conn.write(&cmd_color(0, 120, 255, ChannelOrder::RGB), false);
    std::thread::sleep(Duration::from_millis(1050));
    let _ = conn.write(&cmd_power(false), false);
    std::thread::sleep(Duration::from_millis(450));
    conn.close();
    Ok(())
}

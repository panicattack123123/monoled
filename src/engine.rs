use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::ambilight::ScreenSampler;
use crate::audio::AudioCaptureHandle;
use crate::ble::{identify_standalone, scan_ble_devices, BleConnection};
use crate::model::{
    AudioMetrics, BleSnapshot, DeviceStatus, LedMode, LedSettings, MonitorInfoItem, MusicStyle,
    SwEffect,
};
use crate::protocol::{
    cmd_brightness, cmd_color, cmd_effect, cmd_effect_speed, cmd_power, hsv_to_rgb, kelvin_to_rgb,
    rgb_to_hsv,
};
use crate::win_api::enumerate_monitors;

#[derive(Debug, Clone)]
pub enum UiEvent {
    ShowPopup { from_hotkey: bool },
    TogglePopup { from_hotkey: bool },
    FullscreenChanged(bool),
    Toast(String),
}

#[derive(Debug, Clone)]
pub enum LedCmd {
    SetPower(bool),
    TogglePower,
    SetColor { r: u8, g: u8, b: u8, stream: bool },
    StreamLiveColor { r: u8, g: u8, b: u8 },
    SetBrightness { value: u8, stream: bool },
    AdjustBrightness(i16),
    SetKelvin { kelvin: u32, stream: bool },
    ApplyPreset { r: u8, g: u8, b: u8, brightness: u8 },
    ToggleMode(LedMode),
    SetHwEffect(u8),
    SetHwSpeed(u8),
    SetSwEffect(SwEffect),
    SetSwSpeed(u8),
    SetSleepTimer(u32),
    ConnectAll,
    DisconnectAll,
    ReloadDevices,
    RefreshColor,
    ScanBle,
    IdentifyDevice(String),
    SystemSuspend { reason_shutdown: bool },
    SystemResume,
    Shutdown,
}

pub struct LedShared {
    pub settings: Mutex<LedSettings>,
    pub snapshot: Mutex<BleSnapshot>,
    pub monitors: Mutex<Vec<MonitorInfoItem>>,
    pub sleep_deadline: Mutex<Option<Instant>>,
    pub events: Mutex<Vec<UiEvent>>,
    pub visible: AtomicBool,
    pub pinned: AtomicBool,
    pub stop: AtomicBool,
    pub system_paused: AtomicBool,
    pub ble_shutdown_done: AtomicBool,
    pub main_hwnd: AtomicIsize,
    pub hook_hwnd: AtomicIsize,
    pub reset_fx_counter: std::sync::atomic::AtomicU64,
}

impl LedShared {
    pub fn new(settings: LedSettings, visible: bool) -> Arc<Self> {
        let init_rgb = (settings.state.r, settings.state.g, settings.state.b);
        let init_devs: Vec<DeviceStatus> = settings
            .devices
            .iter()
            .map(|d| DeviceStatus {
                address: d.address.to_uppercase(),
                name: d.name.clone(),
                ble_name: d.ble_name.clone(),
                rgb_order: d.rgb_order,
                enabled: d.enabled,
                connected: false,
                connecting: false,
                last_error: String::new(),
            })
            .collect();
        let monitors = enumerate_monitors();
        Arc::new(Self {
            settings: Mutex::new(settings),
            snapshot: Mutex::new(BleSnapshot {
                devices: init_devs,
                live_rgb: init_rgb,
                ..Default::default()
            }),
            monitors: Mutex::new(monitors),
            sleep_deadline: Mutex::new(None),
            events: Mutex::new(Vec::new()),
            visible: AtomicBool::new(visible),
            pinned: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            system_paused: AtomicBool::new(false),
            ble_shutdown_done: AtomicBool::new(false),
            main_hwnd: AtomicIsize::new(0),
            hook_hwnd: AtomicIsize::new(0),
            reset_fx_counter: std::sync::atomic::AtomicU64::new(0),
        })
    }

    pub fn request_repaint_if_visible(&self, ctx: &egui::Context) {
        if self.visible.load(Ordering::Relaxed) {
            ctx.request_repaint();
        }
    }

    pub fn push_event(&self, ev: UiEvent) {
        if let Ok(mut q) = self.events.lock() {
            q.push(ev);
        }
    }

    pub fn drain_events(&self) -> Vec<UiEvent> {
        if let Ok(mut q) = self.events.lock() {
            std::mem::take(&mut *q)
        } else {
            Vec::new()
        }
    }

    pub fn save_now(&self) {
        if let Ok(s) = self.settings.lock() {
            s.save();
        }
    }

    pub fn refresh_monitors(&self) {
        let list = enumerate_monitors();
        if let Ok(mut m) = self.monitors.lock() {
            *m = list;
        }
    }
}

pub fn spawn_engine(shared: Arc<LedShared>, ctx: egui::Context) -> Sender<LedCmd> {
    let (tx, rx) = mpsc::channel::<LedCmd>();

    // Thread 1: Native WinRT BLE connection & command worker
    {
        let sh = shared.clone();
        let c = ctx.clone();
        let tx_self = tx.clone();
        std::thread::spawn(move || {
            run_ble_worker(sh, rx, tx_self, c);
        });
    }

    // Thread 2: Effects, Ambilight, Music Sync & Sleep Timer loop
    {
        let sh = shared.clone();
        let c = ctx;
        let tx_fx = tx.clone();
        std::thread::spawn(move || {
            run_effects_worker(sh, tx_fx, c);
        });
    }

    tx
}

fn sync_device_snapshot(
    shared: &Arc<LedShared>,
    conns: &HashMap<String, BleConnection>,
    connecting_set: &[String],
    errors: &HashMap<String, String>,
    ctx: &egui::Context,
) {
    let saved = shared
        .settings
        .lock()
        .map(|s| s.devices.clone())
        .unwrap_or_default();

    let mut statuses = Vec::with_capacity(saved.len());
    let mut connected_count = 0usize;
    let mut connecting_any = false;

    for d in &saved {
        let addr = d.address.to_uppercase();
        let connected = conns.contains_key(&addr);
        let connecting = connecting_set.iter().any(|x| x == &addr);
        if connected {
            connected_count += 1;
        }
        if connecting {
            connecting_any = true;
        }
        statuses.push(DeviceStatus {
            address: addr.clone(),
            name: d.name.clone(),
            ble_name: d.ble_name.clone(),
            rgb_order: d.rgb_order,
            enabled: d.enabled,
            connected,
            connecting,
            last_error: errors.get(&addr).cloned().unwrap_or_default(),
        });
    }

    if let Ok(mut snap) = shared.snapshot.lock() {
        snap.connected = connected_count > 0;
        snap.connected_count = connected_count;
        snap.connecting = connecting_any;
        snap.devices = statuses;
    }
    shared.request_repaint_if_visible(ctx);
}

fn write_all(
    conns: &mut HashMap<String, BleConnection>,
    errors: &mut HashMap<String, String>,
    stream: bool,
    make_payload: impl Fn(crate::protocol::ChannelOrder) -> [u8; 9],
) -> bool {
    let mut failed = Vec::new();
    let mut any_ok = false;
    for (addr, conn) in conns.iter_mut() {
        let pkt = make_payload(conn.rgb_order);
        match conn.write(&pkt, stream) {
            Ok(sent) => {
                if sent {
                    any_ok = true;
                }
            }
            Err(e) => {
                errors.insert(addr.clone(), e);
                failed.push(addr.clone());
            }
        }
    }
    for addr in failed {
        if let Some(c) = conns.remove(&addr) {
            c.close();
        }
    }
    any_ok
}

fn write_addrs(
    conns: &mut HashMap<String, BleConnection>,
    errors: &mut HashMap<String, String>,
    addrs: &[String],
    stream: bool,
    make_payload: impl Fn(crate::protocol::ChannelOrder) -> [u8; 9],
) -> bool {
    let mut failed = Vec::new();
    let mut any_ok = false;
    for addr in addrs {
        if let Some(conn) = conns.get_mut(addr) {
            let pkt = make_payload(conn.rgb_order);
            match conn.write(&pkt, stream) {
                Ok(sent) => {
                    if sent {
                        any_ok = true;
                    }
                }
                Err(e) => {
                    errors.insert(addr.clone(), e);
                    failed.push(addr.clone());
                }
            }
        }
    }
    for addr in failed {
        if let Some(c) = conns.remove(&addr) {
            c.close();
        }
    }
    any_ok
}

fn connect_missing(
    shared: &Arc<LedShared>,
    conns: &mut HashMap<String, BleConnection>,
    errors: &mut HashMap<String, String>,
    ctx: &egui::Context,
) -> Vec<String> {
    let saved = shared
        .settings
        .lock()
        .map(|s| s.devices.clone())
        .unwrap_or_default();

    // Update rgb_order for already connected devices & drop removed/disabled ones
    let enabled_map: HashMap<String, crate::model::SavedDevice> = saved
        .iter()
        .filter(|d| d.enabled)
        .map(|d| (d.address.to_uppercase(), d.clone()))
        .collect();

    let to_drop: Vec<String> = conns
        .keys()
        .filter(|a| !enabled_map.contains_key(*a))
        .cloned()
        .collect();
    for addr in to_drop {
        if let Some(c) = conns.remove(&addr) {
            c.close();
        }
    }
    for (addr, conn) in conns.iter_mut() {
        if let Some(cfg) = enabled_map.get(addr) {
            conn.rgb_order = cfg.rgb_order;
        }
    }

    let missing: Vec<crate::model::SavedDevice> = enabled_map
        .into_values()
        .filter(|d| !conns.contains_key(&d.address.to_uppercase()))
        .collect();

    if missing.is_empty() {
        sync_device_snapshot(shared, conns, &[], errors, ctx);
        return Vec::new();
    }

    let mut newly_connected = Vec::new();
    for dev in missing {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let addr = dev.address.to_uppercase();
        sync_device_snapshot(shared, conns, &[addr.clone()], errors, ctx);
        match BleConnection::connect(&addr, dev.rgb_order) {
            Ok(conn) => {
                errors.remove(&addr);
                conns.insert(addr.clone(), conn);
                newly_connected.push(addr);
            }
            Err(e) => {
                errors.insert(addr, e);
            }
        }
        sync_device_snapshot(shared, conns, &[], errors, ctx);
    }

    if !newly_connected.is_empty() && !shared.system_paused.load(Ordering::Relaxed) {
        apply_state_to_addrs(shared, conns, errors, &newly_connected);
        sync_device_snapshot(shared, conns, &[], errors, ctx);
    }

    newly_connected
}

fn apply_state_to_addrs(
    shared: &Arc<LedShared>,
    conns: &mut HashMap<String, BleConnection>,
    errors: &mut HashMap<String, String>,
    addrs: &[String],
) {
    if addrs.is_empty() {
        return;
    }
    let (st, ambi) = match shared.settings.lock() {
        Ok(s) => (s.state.clone(), s.ambilight.clone()),
        Err(_) => return,
    };
    if !st.power {
        write_addrs(conns, errors, addrs, false, |_| cmd_power(false));
        return;
    }
    write_addrs(conns, errors, addrs, false, |_| cmd_power(true));
    std::thread::sleep(Duration::from_millis(75));
    write_addrs(conns, errors, addrs, false, |_| cmd_brightness(st.brightness));
    std::thread::sleep(Duration::from_millis(65));
    match st.mode {
        LedMode::HwEffect => {
            write_addrs(conns, errors, addrs, false, |_| cmd_effect(st.hw_effect));
            std::thread::sleep(Duration::from_millis(60));
            write_addrs(conns, errors, addrs, false, |_| cmd_effect_speed(st.hw_speed));
        }
        LedMode::Color => {
            let (cr, cg, cb) = ambi.calibrate_rgb(st.r, st.g, st.b);
            write_addrs(conns, errors, addrs, false, |ord| cmd_color(cr, cg, cb, ord));
        }
        LedMode::Ambilight | LedMode::Music | LedMode::SwEffect => {
            // Trigger immediate fresh live frame to the newly reconnected strip
            shared.reset_fx_counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn apply_current_state(
    shared: &Arc<LedShared>,
    conns: &mut HashMap<String, BleConnection>,
    errors: &mut HashMap<String, String>,
) {
    let addrs: Vec<String> = conns.keys().cloned().collect();
    apply_state_to_addrs(shared, conns, errors, &addrs);
}

fn run_ble_worker(
    shared: Arc<LedShared>,
    rx: Receiver<LedCmd>,
    _tx: Sender<LedCmd>,
    ctx: egui::Context,
) {
    let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };

    let mut conns: HashMap<String, BleConnection> = HashMap::new();
    let mut errors: HashMap<String, String> = HashMap::new();
    let mut manual_disconnect = false;
    let mut last_reconnect_attempt: Option<Instant> = None;
    let mut reconnect_backoff = Duration::from_secs(3);
    let mut last_health_check = Instant::now();
    let mut dirty_save: Option<Instant> = None;

    // Initial auto-connect on startup
    let auto_conn = shared
        .settings
        .lock()
        .map(|s| s.auto_connect && !s.devices.is_empty())
        .unwrap_or(false);
    if auto_conn {
        let _ = connect_missing(&shared, &mut conns, &mut errors, &ctx);
        last_reconnect_attempt = Some(Instant::now());
    }

    let mut shutdown_requested = false;
    while !shutdown_requested && !shared.stop.load(Ordering::Relaxed) {
        // Wait briefly for next command, then drain & coalesce rapid streaming packets
        let first_cmd = match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(c) => Some(c),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        let mut batch = Vec::new();
        if let Some(c) = first_cmd {
            batch.push(c);
            loop {
                match rx.try_recv() {
                    Ok(next) => batch.push(next),
                    Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                }
            }
        }

        // Coalesce burst streaming updates while flushing pending ones before unrelated commands
        let mut coalesced = Vec::with_capacity(batch.len());
        let mut pending_stream_color: Option<(u8, u8, u8)> = None;
        let mut pending_live_color: Option<(u8, u8, u8)> = None;
        let mut pending_stream_br: Option<u8> = None;
        let mut pending_stream_kelvin: Option<u32> = None;

        let flush_pending = |out: &mut Vec<LedCmd>,
                             sc: &mut Option<(u8, u8, u8)>,
                             lc: &mut Option<(u8, u8, u8)>,
                             sb: &mut Option<u8>,
                             sk: &mut Option<u32>| {
            if let Some((r, g, b)) = sc.take() {
                out.push(LedCmd::SetColor { r, g, b, stream: true });
            }
            if let Some((r, g, b)) = lc.take() {
                out.push(LedCmd::StreamLiveColor { r, g, b });
            }
            if let Some(v) = sb.take() {
                out.push(LedCmd::SetBrightness { value: v, stream: true });
            }
            if let Some(k) = sk.take() {
                out.push(LedCmd::SetKelvin { kelvin: k, stream: true });
            }
        };

        for cmd in batch {
            match cmd {
                LedCmd::SetColor { r, g, b, stream: true } => {
                    pending_stream_color = Some((r, g, b));
                }
                LedCmd::StreamLiveColor { r, g, b } => {
                    pending_live_color = Some((r, g, b));
                }
                LedCmd::SetBrightness { value, stream: true } => {
                    pending_stream_br = Some(value);
                }
                LedCmd::SetKelvin { kelvin, stream: true } => {
                    pending_stream_kelvin = Some(kelvin);
                }
                LedCmd::Shutdown => {
                    pending_stream_color = None;
                    pending_live_color = None;
                    pending_stream_br = None;
                    pending_stream_kelvin = None;
                    coalesced.push(LedCmd::Shutdown);
                }
                other => {
                    flush_pending(
                        &mut coalesced,
                        &mut pending_stream_color,
                        &mut pending_live_color,
                        &mut pending_stream_br,
                        &mut pending_stream_kelvin,
                    );
                    coalesced.push(other);
                }
            }
        }
        flush_pending(
            &mut coalesced,
            &mut pending_stream_color,
            &mut pending_live_color,
            &mut pending_stream_br,
            &mut pending_stream_kelvin,
        );

        for cmd in coalesced {
            match cmd {
                LedCmd::Shutdown => {
                    shutdown_requested = true;
                    break;
                }
                LedCmd::SetPower(on) => {
                    shared.system_paused.store(false, Ordering::Release);
                    if let Ok(mut s) = shared.settings.lock() {
                        s.state.power = on;
                    }
                    dirty_save = Some(Instant::now());
                    let newly = if on && conns.is_empty() && !manual_disconnect {
                        connect_missing(&shared, &mut conns, &mut errors, &ctx)
                    } else {
                        Vec::new()
                    };
                    if newly.is_empty() {
                        apply_current_state(&shared, &mut conns, &mut errors);
                    }
                    sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
                }
                LedCmd::TogglePower => {
                    shared.system_paused.store(false, Ordering::Release);
                    let next = shared
                        .settings
                        .lock()
                        .map(|s| !s.state.power)
                        .unwrap_or(true);
                    if let Ok(mut s) = shared.settings.lock() {
                        s.state.power = next;
                    }
                    dirty_save = Some(Instant::now());
                    let newly = if next && conns.is_empty() && !manual_disconnect {
                        connect_missing(&shared, &mut conns, &mut errors, &ctx)
                    } else {
                        Vec::new()
                    };
                    if newly.is_empty() {
                        apply_current_state(&shared, &mut conns, &mut errors);
                    }
                    sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
                }
                LedCmd::SetColor { r, g, b, stream } => {
                    shared.system_paused.store(false, Ordering::Release);
                    let (was_off, keep_dynamic, cal_rgb) = if let Ok(mut s) = shared.settings.lock() {
                        let wo = !s.state.power;
                        s.state.power = true;
                        s.state.r = r;
                        s.state.g = g;
                        s.state.b = b;
                        let kd = (s.state.mode == LedMode::SwEffect
                            && s.state.sw_effect == SwEffect::Breathing)
                            || (s.state.mode == LedMode::Music
                                && s.music.style == MusicStyle::BassPulse);
                        if !kd && s.state.mode != LedMode::Color {
                            s.state.mode = LedMode::Color;
                        }
                        let cal = s.ambilight.calibrate_rgb(r, g, b);
                        (wo, kd, cal)
                    } else {
                        (false, false, (r, g, b))
                    };
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.live_rgb = (r, g, b);
                    }
                    dirty_save = Some(Instant::now());
                    if was_off {
                        write_all(&mut conns, &mut errors, false, |_| cmd_power(true));
                        std::thread::sleep(Duration::from_millis(65));
                    }
                    if !keep_dynamic {
                        write_all(&mut conns, &mut errors, stream, |ord| {
                            cmd_color(cal_rgb.0, cal_rgb.1, cal_rgb.2, ord)
                        });
                    }
                    if !stream {
                        sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
                    }
                }
                LedCmd::StreamLiveColor { r, g, b } => {
                    if !conns.is_empty() && !shared.system_paused.load(Ordering::Relaxed) {
                        write_all(&mut conns, &mut errors, true, |ord| cmd_color(r, g, b, ord));
                    }
                }
                LedCmd::SetBrightness { value, stream } => {
                    let v = value.clamp(1, 100);
                    if let Ok(mut s) = shared.settings.lock() {
                        s.state.brightness = v;
                    }
                    dirty_save = Some(Instant::now());
                    write_all(&mut conns, &mut errors, stream, |_| cmd_brightness(v));
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::AdjustBrightness(delta) => {
                    let v = if let Ok(mut s) = shared.settings.lock() {
                        let next = (s.state.brightness as i16 + delta).clamp(1, 100) as u8;
                        s.state.brightness = next;
                        next
                    } else {
                        75
                    };
                    dirty_save = Some(Instant::now());
                    write_all(&mut conns, &mut errors, false, |_| cmd_brightness(v));
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::SetKelvin { kelvin, stream } => {
                    shared.system_paused.store(false, Ordering::Release);
                    let k = kelvin.clamp(1800, 9500);
                    let (r, g, b) = kelvin_to_rgb(k);
                    let (was_off, cal_rgb) = if let Ok(mut s) = shared.settings.lock() {
                        let wo = !s.state.power;
                        s.state.power = true;
                        s.state.kelvin = k;
                        s.state.r = r;
                        s.state.g = g;
                        s.state.b = b;
                        s.state.mode = LedMode::Color;
                        let cal = s.ambilight.calibrate_rgb(r, g, b);
                        (wo, cal)
                    } else {
                        (false, (r, g, b))
                    };
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.live_rgb = (r, g, b);
                    }
                    dirty_save = Some(Instant::now());
                    if was_off {
                        write_all(&mut conns, &mut errors, false, |_| cmd_power(true));
                        std::thread::sleep(Duration::from_millis(65));
                    }
                    write_all(&mut conns, &mut errors, stream, |ord| {
                        cmd_color(cal_rgb.0, cal_rgb.1, cal_rgb.2, ord)
                    });
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::ApplyPreset { r, g, b, brightness } => {
                    shared.system_paused.store(false, Ordering::Release);
                    let br = brightness.clamp(1, 100);
                    if let Ok(mut s) = shared.settings.lock() {
                        s.state.power = true;
                        s.state.mode = LedMode::Color;
                        s.state.r = r;
                        s.state.g = g;
                        s.state.b = b;
                        s.state.brightness = br;
                    }
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.live_rgb = (r, g, b);
                    }
                    dirty_save = Some(Instant::now());
                    apply_current_state(&shared, &mut conns, &mut errors);
                    sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
                }
                LedCmd::ToggleMode(mode) => {
                    shared.system_paused.store(false, Ordering::Release);
                    if let Ok(mut s) = shared.settings.lock() {
                        if s.state.power && s.state.mode == mode {
                            s.state.mode = LedMode::Color;
                        } else {
                            s.state.power = true;
                            s.state.mode = mode;
                        }
                    }
                    dirty_save = Some(Instant::now());
                    shared.reset_fx_counter.fetch_add(1, Ordering::Relaxed);
                    apply_current_state(&shared, &mut conns, &mut errors);
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::SetHwEffect(code) => {
                    shared.system_paused.store(false, Ordering::Release);
                    let speed = if let Ok(mut s) = shared.settings.lock() {
                        s.state.power = true;
                        s.state.mode = LedMode::HwEffect;
                        s.state.hw_effect = code;
                        s.state.hw_speed
                    } else {
                        60
                    };
                    dirty_save = Some(Instant::now());
                    write_all(&mut conns, &mut errors, false, |_| cmd_power(true));
                    std::thread::sleep(Duration::from_millis(65));
                    write_all(&mut conns, &mut errors, false, |_| cmd_effect(code));
                    std::thread::sleep(Duration::from_millis(55));
                    write_all(&mut conns, &mut errors, false, |_| cmd_effect_speed(speed));
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::SetHwSpeed(speed) => {
                    let sp = speed.min(100);
                    let in_hw = if let Ok(mut s) = shared.settings.lock() {
                        s.state.hw_speed = sp;
                        s.state.mode == LedMode::HwEffect
                    } else {
                        false
                    };
                    dirty_save = Some(Instant::now());
                    if in_hw {
                        write_all(&mut conns, &mut errors, false, |_| cmd_effect_speed(sp));
                    }
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::SetSwEffect(ef) => {
                    shared.system_paused.store(false, Ordering::Release);
                    if let Ok(mut s) = shared.settings.lock() {
                        s.state.power = true;
                        s.state.mode = LedMode::SwEffect;
                        s.state.sw_effect = ef;
                    }
                    dirty_save = Some(Instant::now());
                    shared.reset_fx_counter.fetch_add(1, Ordering::Relaxed);
                    write_all(&mut conns, &mut errors, false, |_| cmd_power(true));
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::SetSwSpeed(speed) => {
                    if let Ok(mut s) = shared.settings.lock() {
                        s.state.sw_speed = speed.clamp(5, 100);
                    }
                    dirty_save = Some(Instant::now());
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::SetSleepTimer(mins) => {
                    if let Ok(mut dl) = shared.sleep_deadline.lock() {
                        if mins == 0 {
                            *dl = None;
                        } else {
                            *dl = Some(Instant::now() + Duration::from_secs(mins as u64 * 60));
                        }
                    }
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.sleep_remaining_secs = mins as u64 * 60;
                    }
                    shared.request_repaint_if_visible(&ctx);
                }
                LedCmd::ConnectAll => {
                    manual_disconnect = false;
                    let newly = connect_missing(&shared, &mut conns, &mut errors, &ctx);
                    let ok = !newly.is_empty() || !conns.is_empty();
                    let lang = shared.settings.lock().map(|s| s.lang).unwrap_or_default();
                    shared.push_event(UiEvent::Toast(
                        if ok {
                            lang.pick("Подключено по Bluetooth", "Connected via Bluetooth")
                        } else {
                            lang.pick("Не удалось подключиться", "Connection failed")
                        }
                        .to_string(),
                    ));
                    last_reconnect_attempt = Some(Instant::now());
                }
                LedCmd::DisconnectAll => {
                    manual_disconnect = true;
                    for (_, c) in conns.drain() {
                        c.close();
                    }
                    sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
                }
                LedCmd::ReloadDevices => {
                    if !manual_disconnect {
                        let _ = connect_missing(&shared, &mut conns, &mut errors, &ctx);
                    } else {
                        // Drop removed devices even if disconnected
                        let enabled_addrs: Vec<String> = shared
                            .settings
                            .lock()
                            .map(|s| {
                                s.devices
                                    .iter()
                                    .filter(|d| d.enabled)
                                    .map(|d| d.address.to_uppercase())
                                    .collect()
                            })
                            .unwrap_or_default();
                        let drop_list: Vec<String> = conns
                            .keys()
                            .filter(|a| !enabled_addrs.contains(*a))
                            .cloned()
                            .collect();
                        for a in drop_list {
                            if let Some(c) = conns.remove(&a) {
                                c.close();
                            }
                        }
                        sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
                    }
                    // If channel order changed while in static color, refresh immediately
                    let info = shared
                        .settings
                        .lock()
                        .map(|s| (s.state.clone(), s.ambilight.clone()))
                        .ok();
                    if let Some((st, ambi)) = info {
                        if st.power && st.mode == LedMode::Color && !conns.is_empty() {
                            let (cr, cg, cb) = ambi.calibrate_rgb(st.r, st.g, st.b);
                            write_all(&mut conns, &mut errors, false, |ord| {
                                cmd_color(cr, cg, cb, ord)
                            });
                        }
                    }
                }
                LedCmd::RefreshColor => {
                    let info = shared
                        .settings
                        .lock()
                        .map(|s| (s.state.clone(), s.ambilight.clone()))
                        .ok();
                    if let Some((st, ambi)) = info {
                        if st.power && !shared.system_paused.load(Ordering::Relaxed) && !conns.is_empty() {
                            if st.mode == LedMode::Color {
                                let (cr, cg, cb) = ambi.calibrate_rgb(st.r, st.g, st.b);
                                write_all(&mut conns, &mut errors, true, |ord| {
                                    cmd_color(cr, cg, cb, ord)
                                });
                            } else {
                                shared.reset_fx_counter.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }
                LedCmd::SystemSuspend { reason_shutdown } => {
                    let should_off = shared
                        .settings
                        .lock()
                        .map(|s| {
                            s.auto_power_on_lock_sleep || (reason_shutdown && s.turn_off_on_quit)
                        })
                        .unwrap_or(false);
                    if should_off {
                        shared.system_paused.store(true, Ordering::Release);
                        if !conns.is_empty() {
                            write_all(&mut conns, &mut errors, false, |_| cmd_power(false));
                        }
                        if reason_shutdown {
                            shared.save_now();
                        }
                    }
                }
                LedCmd::SystemResume => {
                    if shared.system_paused.swap(false, Ordering::AcqRel) {
                        let should_restore = shared
                            .settings
                            .lock()
                            .map(|s| s.state.power)
                            .unwrap_or(false);
                        if should_restore {
                            // Drop any connections Windows tore down during sleep before restoring
                            let dropped: Vec<String> = conns
                                .iter()
                                .filter(|(_, c)| !c.is_connected())
                                .map(|(a, _)| a.clone())
                                .collect();
                            for a in dropped {
                                if let Some(c) = conns.remove(&a) {
                                    c.close();
                                }
                            }
                            if !conns.is_empty() {
                                apply_current_state(&shared, &mut conns, &mut errors);
                            }
                            if !manual_disconnect {
                                reconnect_backoff = Duration::from_secs(2);
                                last_reconnect_attempt = None;
                                let _ = connect_missing(&shared, &mut conns, &mut errors, &ctx);
                            }
                            shared.reset_fx_counter.fetch_add(1, Ordering::Relaxed);
                            sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
                        }
                    }
                }
                LedCmd::ScanBle => {
                    let already = shared
                        .snapshot
                        .lock()
                        .map(|s| s.scanning)
                        .unwrap_or(false);
                    if !already {
                        if let Ok(mut snap) = shared.snapshot.lock() {
                            snap.scanning = true;
                        }
                        shared.request_repaint_if_visible(&ctx);
                        let sh = shared.clone();
                        let c = ctx.clone();
                        std::thread::spawn(move || {
                            let co = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                            let res = scan_ble_devices(Duration::from_secs(5), &sh.stop);
                            if let Ok(mut snap) = sh.snapshot.lock() {
                                snap.scanning = false;
                                if let Ok(list) = res {
                                    snap.scanned = list;
                                }
                            }
                            sh.request_repaint_if_visible(&c);
                            if co {
                                unsafe {
                                    CoUninitialize();
                                }
                            }
                        });
                    }
                }
                LedCmd::IdentifyDevice(addr) => {
                    let upper = addr.to_uppercase();
                    if let Some(conn) = conns.get_mut(&upper) {
                        let ord = conn.rgb_order;
                        let _ = conn.write(&cmd_power(true), false);
                        std::thread::sleep(Duration::from_millis(100));
                        let _ = conn.write(&cmd_brightness(24), false);
                        std::thread::sleep(Duration::from_millis(100));
                        let _ = conn.write(&cmd_color(0, 120, 255, ord), false);
                        std::thread::sleep(Duration::from_millis(1050));
                        apply_current_state(&shared, &mut conns, &mut errors);
                        shared.reset_fx_counter.fetch_add(1, Ordering::Relaxed);
                    } else {
                        let sh = shared.clone();
                        let c = ctx.clone();
                        std::thread::spawn(move || {
                            let co = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                            let ok = identify_standalone(&upper).is_ok();
                            let lang = sh.settings.lock().map(|s| s.lang).unwrap_or_default();
                            sh.push_event(UiEvent::Toast(
                                if ok {
                                    lang.pick("Сигнал отправлен", "Blink signal sent")
                                } else {
                                    lang.pick("Устройство недоступно", "Device unreachable")
                                }
                                .to_string(),
                            ));
                            sh.request_repaint_if_visible(&c);
                            if co {
                                unsafe {
                                    CoUninitialize();
                                }
                            }
                        });
                    }
                }
            }
        }

        if shutdown_requested {
            break;
        }

        // Debounced config save
        if let Some(ts) = dirty_save {
            if ts.elapsed() >= Duration::from_millis(400) {
                shared.save_now();
                dirty_save = None;
            }
        }

        // Periodic link health check (detect unplugged/dropped strips)
        if last_health_check.elapsed() >= Duration::from_secs(3) {
            last_health_check = Instant::now();
            let dropped: Vec<String> = conns
                .iter()
                .filter(|(_, c)| !c.is_connected())
                .map(|(a, _)| a.clone())
                .collect();
            if !dropped.is_empty() {
                for a in dropped {
                    if let Some(c) = conns.remove(&a) {
                        c.close();
                    }
                }
                sync_device_snapshot(&shared, &conns, &[], &errors, &ctx);
            }
        }

        // Background auto-reconnect with gentle backoff
        let is_scanning = shared.snapshot.lock().map(|s| s.scanning).unwrap_or(false);
        let (should_auto, expected_enabled) = shared
            .settings
            .lock()
            .map(|s| {
                let cnt = s.devices.iter().filter(|d| d.enabled).count();
                (s.auto_connect && cnt > 0, cnt)
            })
            .unwrap_or((false, 0));

        let due_reconnect = last_reconnect_attempt
            .map(|t| t.elapsed() >= reconnect_backoff)
            .unwrap_or(true);

        if should_auto
            && !manual_disconnect
            && !is_scanning
            && !shared.system_paused.load(Ordering::Relaxed)
            && conns.len() < expected_enabled
            && due_reconnect
        {
            let newly = connect_missing(&shared, &mut conns, &mut errors, &ctx);
            let got_any = !newly.is_empty();
            last_reconnect_attempt = Some(Instant::now());
            reconnect_backoff = if got_any {
                Duration::from_secs(3)
            } else {
                (reconnect_backoff + Duration::from_secs(3)).min(Duration::from_secs(14))
            };
        }
    }

    // Clean shutdown path: honor turn_off_on_quit & flush BLE packets before exit
    let turn_off = shared
        .settings
        .lock()
        .map(|s| s.turn_off_on_quit)
        .unwrap_or(false);
    if turn_off && !conns.is_empty() {
        write_all(&mut conns, &mut errors, false, |_| cmd_power(false));
        std::thread::sleep(Duration::from_millis(450));
    }
    for (_, c) in conns.drain() {
        c.close();
    }
    shared.save_now();
    shared.ble_shutdown_done.store(true, Ordering::Release);
    if co_ok {
        unsafe {
            CoUninitialize();
        }
    }
}

fn run_effects_worker(shared: Arc<LedShared>, tx: Sender<LedCmd>, ctx: egui::Context) {
    let mut sampler: Option<ScreenSampler> = None;
    let mut audio_cap: Option<AudioCaptureHandle> = None;

    let mut sr = 255.0_f32;
    let mut sg = 20.0_f32;
    let mut sb = 147.0_f32;
    let mut last_sent: Option<(u8, u8, u8)> = None;
    let mut prev_mode: Option<LedMode> = None;
    let mut prev_reset_gen = 0u64;
    let mut t = 0.0_f32;
    let mut neon_hue = 0.88_f32;
    let mut fire_cur = 0.8_f32;
    let mut fire_target = 0.8_f32;
    let mut rng_state: u32 = 0x1337_BEEF;
    let mut last_sleep_tick = Instant::now();
    let mut last_ui_push = Instant::now();
    let mut last_monitor_refresh: Option<Instant> = None;

    while !shared.stop.load(Ordering::Relaxed) {
        // Sleep timer tick
        if last_sleep_tick.elapsed() >= Duration::from_millis(500) {
            last_sleep_tick = Instant::now();
            let expired = if let Ok(mut dl) = shared.sleep_deadline.lock() {
                if let Some(end) = *dl {
                    let now = Instant::now();
                    if now >= end {
                        *dl = None;
                        if let Ok(mut snap) = shared.snapshot.lock() {
                            snap.sleep_remaining_secs = 0;
                        }
                        true
                    } else {
                        let rem = (end - now).as_secs() + 1;
                        if let Ok(mut snap) = shared.snapshot.lock() {
                            snap.sleep_remaining_secs = rem;
                        }
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if expired {
                let _ = tx.send(LedCmd::SetPower(false));
                shared.request_repaint_if_visible(&ctx);
            }
        }

        let (power, mode, st_r, st_g, st_b, sw_effect, sw_speed, ambi_cfg, music_cfg) =
            match shared.settings.lock() {
                Ok(s) => (
                    s.state.power,
                    s.state.mode,
                    s.state.r,
                    s.state.g,
                    s.state.b,
                    s.state.sw_effect,
                    s.state.sw_speed,
                    s.ambilight.clone(),
                    s.music.clone(),
                ),
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(120));
                    continue;
                }
            };

        let reset_gen = shared.reset_fx_counter.load(Ordering::Relaxed);
        if prev_mode != Some(mode) || reset_gen != prev_reset_gen {
            prev_mode = Some(mode);
            prev_reset_gen = reset_gen;
            last_sent = None;
            if let Some(ref mut smp) = sampler {
                smp.reset_temporal();
            }
        }

        if !power
            || shared.system_paused.load(Ordering::Relaxed)
            || !matches!(mode, LedMode::Ambilight | LedMode::Music | LedMode::SwEffect)
        {
            last_sent = None;
            if sampler.is_some() {
                sampler = None;
            }
            if let Some(cap) = audio_cap.take() {
                cap.stop();
                if let Ok(mut snap) = shared.snapshot.lock() {
                    snap.audio = AudioMetrics::default();
                }
            }
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }

        if mode != LedMode::Ambilight && sampler.is_some() {
            sampler = None;
        }
        if mode != LedMode::Music {
            if let Some(cap) = audio_cap.take() {
                cap.stop();
                if let Ok(mut snap) = shared.snapshot.lock() {
                    snap.audio = AudioMetrics::default();
                }
            }
        }

        match mode {
            LedMode::Ambilight => {
                let any_connected = shared
                    .snapshot
                    .lock()
                    .map(|s| s.connected)
                    .unwrap_or(false);
                if !any_connected {
                    // Do not burn CPU/DWM screen capture while no BLE LED strip is connected.
                    if sampler.is_some() {
                        sampler = None;
                    }
                    last_sent = None;
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                let tick_start = Instant::now();
                if sampler.is_none() {
                    sampler = ScreenSampler::new();
                }
                if last_monitor_refresh
                    .map(|t| t.elapsed() >= Duration::from_secs(3))
                    .unwrap_or(true)
                {
                    shared.refresh_monitors();
                    last_monitor_refresh = Some(Instant::now());
                }
                let monitors = shared.monitors.lock().map(|m| m.clone()).unwrap_or_default();
                if let Some(ref mut smp) = sampler {
                    if let Some(sample) = smp.sample(&monitors, &ambi_cfg) {
                        let (ir, ig, ib) = sample.led_rgb;
                        let (pr, pg, pb) = sample.preview_rgb;

                        let should_send = match last_sent {
                            None => true,
                            Some((lr, lg, lb)) => {
                                let diff = (ir as i16 - lr as i16).abs()
                                    + (ig as i16 - lg as i16).abs()
                                    + (ib as i16 - lb as i16).abs();
                                diff >= 3
                                    || ((ir, ig, ib) == (0, 0, 0) && (lr, lg, lb) != (0, 0, 0))
                            }
                        };
                        if should_send {
                            let _ = tx.send(LedCmd::StreamLiveColor { r: ir, g: ig, b: ib });
                            last_sent = Some((ir, ig, ib));
                        }
                        if last_ui_push.elapsed() >= Duration::from_millis(55) {
                            last_ui_push = Instant::now();
                            if let Ok(mut snap) = shared.snapshot.lock() {
                                snap.live_rgb = (pr, pg, pb);
                            }
                            shared.request_repaint_if_visible(&ctx);
                        }
                    }
                }
                let fps = ambi_cfg.fps.clamp(4, 24) as u64;
                let target_dur = Duration::from_millis((1000 / fps).max(38));
                if let Some(rem) = target_dur.checked_sub(tick_start.elapsed()) {
                    std::thread::sleep(rem);
                }
            }
            LedMode::Music => {
                if audio_cap.is_none() {
                    audio_cap = Some(AudioCaptureHandle::start(music_cfg.auto_gain));
                }
                if let Some(ref cap) = audio_cap {
                    cap.set_auto_gain(music_cfg.auto_gain);
                    let out = cap.snapshot();
                    let m = out.metrics;
                    let sens = music_cfg.sensitivity.clamp(0.4, 3.0);
                    let level = (m.level * sens).clamp(0.0, 1.0);
                    let bass = (m.bass * sens).clamp(0.0, 1.0);
                    let mid = (m.mid * sens).clamp(0.0, 1.0);
                    let treble = (m.treble * sens).clamp(0.0, 1.0);
                    let beat = (m.beat * sens).clamp(0.0, 1.0);
                    let min_br = (music_cfg.min_brightness as f32 / 100.0).clamp(0.0, 0.45);

                    let (tr, tg, tb) = match music_cfg.style {
                        MusicStyle::Spectrum => {
                            let rr = ((bass * 1.15 + beat * 0.4) * 255.0).clamp(0.0, 255.0);
                            let gg = ((mid * 1.15) * 255.0).clamp(0.0, 255.0);
                            let bb = ((treble * 1.25 + mid * 0.25) * 255.0).clamp(0.0, 255.0);
                            if rr.max(gg).max(bb) < 255.0 * min_br {
                                neon_hue = (neon_hue + 0.002) % 1.0;
                                let (fr, fg, fb) = hsv_to_rgb(neon_hue, 0.85, min_br);
                                (fr as f32, fg as f32, fb as f32)
                            } else {
                                (rr, gg, bb)
                            }
                        }
                        MusicStyle::NeonBeat => {
                            neon_hue = (neon_hue + 0.003 + beat * 0.16) % 1.0;
                            let val = (min_br + level.max(bass) * (1.0 - min_br)).clamp(0.0, 1.0);
                            let (fr, fg, fb) = hsv_to_rgb(neon_hue, 0.96, val);
                            (fr as f32, fg as f32, fb as f32)
                        }
                        MusicStyle::BassPulse => {
                            let (bh, bs, _) = rgb_to_hsv(st_r, st_g, st_b);
                            let h = (bh + beat * 0.07) % 1.0;
                            let val = (min_br + (bass * 0.95).max(level * 0.85) * (1.0 - min_br))
                                .clamp(0.0, 1.0);
                            let (fr, fg, fb) = hsv_to_rgb(h, bs.max(0.18), val);
                            (fr as f32, fg as f32, fb as f32)
                        }
                    };

                    // Asymmetric attack / release smoothing: instant beat pop, silky falloff
                    let atk = music_cfg.attack.clamp(0.25, 0.98);
                    let rel = (1.0 - music_cfg.release).clamp(0.10, 0.90);
                    sr += (tr - sr) * if tr > sr { atk } else { rel };
                    sg += (tg - sg) * if tg > sg { atk } else { rel };
                    sb += (tb - sb) * if tb > sb { atk } else { rel };

                    let ir = sr.round().clamp(0.0, 255.0) as u8;
                    let ig = sg.round().clamp(0.0, 255.0) as u8;
                    let ib = sb.round().clamp(0.0, 255.0) as u8;

                    let (cr, cg, cb) = ambi_cfg.calibrate_rgb(ir, ig, ib);
                    let should_send = match last_sent {
                        None => true,
                        Some((lr, lg, lb)) => {
                            let diff = (cr as i16 - lr as i16).abs()
                                + (cg as i16 - lg as i16).abs()
                                + (cb as i16 - lb as i16).abs();
                            diff >= 4 || ((cr, cg, cb) == (0, 0, 0) && (lr, lg, lb) != (0, 0, 0))
                        }
                    };
                    if should_send {
                        let _ = tx.send(LedCmd::StreamLiveColor { r: cr, g: cg, b: cb });
                        last_sent = Some((cr, cg, cb));
                    }

                    if last_ui_push.elapsed() >= Duration::from_millis(42) {
                        last_ui_push = Instant::now();
                        if let Ok(mut snap) = shared.snapshot.lock() {
                            snap.live_rgb = (ir, ig, ib);
                            snap.audio = AudioMetrics {
                                level,
                                bass,
                                mid,
                                treble,
                                beat,
                                is_fft: m.is_fft,
                            };
                            snap.audio_device_name = out.device_name;
                        }
                        shared.request_repaint_if_visible(&ctx);
                    }
                }
                let fps = music_cfg.fps.clamp(4, 24) as u64;
                std::thread::sleep(Duration::from_millis((1000 / fps).max(38)));
            }
            LedMode::SwEffect => {
                let dt = 0.052_f32;
                let rate = 0.25 + (sw_speed as f32 / 100.0) * 2.2;
                t += dt * rate;

                let (ir, ig, ib) = match sw_effect {
                    SwEffect::Breathing => {
                        let (bh, bs, bv) = rgb_to_hsv(st_r, st_g, st_b);
                        let wave = 0.14 + 0.86 * (0.5 - 0.5 * (t * 1.4).cos());
                        hsv_to_rgb(bh, bs, (bv * wave).max(0.08))
                    }
                    SwEffect::RainbowWave => hsv_to_rgb((t * 0.08) % 1.0, 0.98, 1.0),
                    SwEffect::Fireplace => {
                        // Fast deterministic xorshift for organic fireplace flicker
                        rng_state ^= rng_state << 13;
                        rng_state ^= rng_state >> 17;
                        rng_state ^= rng_state << 5;
                        let r01 = (rng_state & 0xFFFF) as f32 / 65535.0;
                        if r01 < 0.28 {
                            rng_state ^= rng_state << 13;
                            rng_state ^= rng_state >> 17;
                            rng_state ^= rng_state << 5;
                            let r2 = (rng_state & 0xFFFF) as f32 / 65535.0;
                            fire_target = 0.42 + r2 * 0.58;
                        }
                        fire_cur += (fire_target - fire_cur) * 0.34;
                        let hue = 0.018 + fire_cur * 0.055;
                        hsv_to_rgb(hue, 0.96, fire_cur)
                    }
                    SwEffect::Ocean => {
                        let wave = 0.5 + 0.5 * (t * 0.7).sin();
                        let hue = 0.51 + wave * 0.14;
                        let val = 0.55 + 0.45 * (0.5 + 0.5 * (t * 1.15 + 1.0).sin());
                        hsv_to_rgb(hue, 0.92, val)
                    }
                    SwEffect::Synthwave => {
                        let wave = 0.5 + 0.5 * (t * 0.85).sin();
                        let hue = 0.52 + wave * 0.40;
                        hsv_to_rgb(hue, 0.97, 0.95)
                    }
                    SwEffect::Aurora => {
                        let w1 = 0.5 + 0.5 * (t * 0.55).sin();
                        let w2 = 0.5 + 0.5 * (t * 0.92 + 2.1).sin();
                        let hue = 0.38 + w1 * 0.44;
                        let sat = 0.82 + 0.16 * w2;
                        let val = 0.65 + 0.35 * w2;
                        hsv_to_rgb(hue, sat, val)
                    }
                };

                let (cr, cg, cb) = ambi_cfg.calibrate_rgb(ir, ig, ib);
                let should_send = match last_sent {
                    None => true,
                    Some((lr, lg, lb)) => {
                        (cr as i16 - lr as i16).abs()
                            + (cg as i16 - lg as i16).abs()
                            + (cb as i16 - lb as i16).abs()
                            >= 3
                    }
                };
                if should_send {
                    let _ = tx.send(LedCmd::StreamLiveColor { r: cr, g: cg, b: cb });
                    last_sent = Some((cr, cg, cb));
                }
                if last_ui_push.elapsed() >= Duration::from_millis(65) {
                    last_ui_push = Instant::now();
                    if let Ok(mut snap) = shared.snapshot.lock() {
                        snap.live_rgb = (ir, ig, ib);
                    }
                    shared.request_repaint_if_visible(&ctx);
                }
                std::thread::sleep(Duration::from_millis(52));
            }
            _ => {}
        }
    }

    if let Some(cap) = audio_cap.take() {
        cap.stop();
    }
}

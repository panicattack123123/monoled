use windows_sys::Win32::Foundation::{LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};

use crate::model::MonitorInfoItem;

pub use mono_core::win::{
    apply_dwm_style, get_foreground_hwnd, hide_hwnd, is_window_visible, park_hwnd_offscreen,
    position_hwnd_on_cursor_monitor, set_hwnd_topmost, show_hwnd_on_cursor_monitor,
    spawn_hidden_poll_guard, to_wide, wake_hidden_hwnd,
};

const MONITORINFOF_PRIMARY: u32 = 1;
const MUTEX_NAME: &str = "Local\\MonoledSingleInstanceMutex";
const SHOW_EVENT_NAME: &str = "Local\\MonoledShowWindowEvent";
const APP_VAL: &str = "Monoled";

pub struct SingleInstanceGuard(mono_core::win::SingleInstanceGuard);

impl SingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        mono_core::win::SingleInstanceGuard::acquire(MUTEX_NAME, SHOW_EVENT_NAME).map(Self)
    }

    pub fn wait_show_requested(&self, timeout_ms: u32) -> bool {
        self.0.wait_show_requested(timeout_ms)
    }
}

pub fn is_autostart_enabled() -> bool {
    mono_core::win::is_autostart_enabled(APP_VAL)
}

pub fn set_autostart(enable: bool) -> Result<(), String> {
    mono_core::win::set_autostart(APP_VAL, enable)
}

pub fn enumerate_monitors() -> Vec<MonitorInfoItem> {
    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        let list = &mut *(data as *mut Vec<MonitorInfoItem>);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: std::mem::zeroed(),
            rcWork: std::mem::zeroed(),
            dwFlags: 0,
        };
        if GetMonitorInfoW(hmon, &mut mi) != 0 {
            let idx = list.len() as i32;
            list.push(MonitorInfoItem {
                index: idx,
                left: mi.rcMonitor.left,
                top: mi.rcMonitor.top,
                width: (mi.rcMonitor.right - mi.rcMonitor.left).max(1),
                height: (mi.rcMonitor.bottom - mi.rcMonitor.top).max(1),
                is_primary: (mi.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
        }
        1
    }

    let mut list: Vec<MonitorInfoItem> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(callback),
            (&mut list as *mut Vec<MonitorInfoItem>) as LPARAM,
        );
    }
    list
}

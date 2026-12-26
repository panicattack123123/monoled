use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::OpenMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};

use crate::model::MonitorInfoItem;

pub use mono_core::win::{
    apply_dwm_style_for_theme, get_foreground_hwnd, get_system_dpi, hide_hwnd,
    hide_window_and_restore_focus, is_monitor_in_fullscreen, is_window_visible, monitor_for_hwnd,
    park_hwnd_offscreen, position_hwnd_on_cursor_monitor, set_hwnd_topmost,
    show_window_fullscreen_aware, to_wide, wake_hidden_hwnd, MonitorTarget, RevealOptions,
    WinEventFullscreenWatcher, WindowAnchor,
};

const MONITORINFOF_PRIMARY: u32 = 1;
const MUTEX_NAME: &str = "Local\\MonoledSingleInstanceMutex";
const SHOW_EVENT_NAME: &str = "Local\\MonoledShowWindowEvent";
const APP_VAL: &str = "Monoled";

pub fn should_hide_tray() -> bool {
    if std::env::args().any(|a| a == "--no-tray") {
        return true;
    }
    unsafe {
        let name = to_wide("Local\\monohub_hide_child_trays");
        let h = OpenMutexW(0x0010_0000, 0, name.as_ptr());
        if !h.is_null() {
            let _ = CloseHandle(h);
            true
        } else {
            false
        }
    }
}

pub struct SingleInstanceGuard(mono_core::win::SingleInstanceGuard);

impl SingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        mono_core::win::SingleInstanceGuard::acquire(MUTEX_NAME, SHOW_EVENT_NAME).map(Self)
    }

    pub fn wait_show_until_stopped(&self) -> bool {
        self.0.wait_show_until_stopped()
    }

    pub fn signal_waiter(&self) {
        self.0.signal_waiter();
    }
}

pub fn show_hwnd_noactivate_topmost(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    unsafe {
        ShowWindow(hwnd_raw as HWND, SW_SHOWNOACTIVATE);
    }
    set_hwnd_topmost(hwnd_raw, true);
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
                work_left: mi.rcWork.left,
                work_top: mi.rcWork.top,
                work_width: (mi.rcWork.right - mi.rcWork.left).max(1),
                work_height: (mi.rcWork.bottom - mi.rcWork.top).max(1),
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

/// Returns true if a non-desktop window is fullscreen on the monitor covering `(mon_left, mon_top, mon_w, mon_h)`
/// (works on multi-monitor setups even when another monitor holds keyboard focus).
pub fn is_monitor_fullscreen(mon_left: i32, mon_top: i32, mon_w: i32, mon_h: i32) -> bool {
    let pt = POINT {
        x: mon_left + (mon_w / 2),
        y: mon_top + (mon_h / 2),
    };
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) as isize };
    is_monitor_in_fullscreen(hmon, 0)
}

use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::System::Threading::OpenMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect,
};

use crate::model::MonitorInfoItem;

pub use mono_core::win::{
    apply_dwm_style_for_theme, get_foreground_hwnd, get_system_dpi, hide_hwnd, is_window_visible,
    park_hwnd_offscreen, position_hwnd_on_cursor_monitor, set_hwnd_topmost,
    show_hwnd_on_cursor_monitor, spawn_hidden_poll_guard, to_wide, wake_hidden_hwnd,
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

/// Returns true if a non-desktop foreground window covers the full monitor rectangle
/// (e.g. fullscreen game, fullscreen YouTube/VLC/Netflix video).
pub fn is_monitor_fullscreen(mon_left: i32, mon_top: i32, mon_w: i32, mon_h: i32) -> bool {
    unsafe {
        let fg: HWND = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let mut class_buf = [0u16; 64];
        let len = GetClassNameW(fg, class_buf.as_mut_ptr(), class_buf.len() as i32);
        if len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
            if matches!(
                class_name.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return false;
            }
        }
        let mut wr: RECT = std::mem::zeroed();
        if GetWindowRect(fg, &mut wr) == 0 {
            return false;
        }
        let tol = 2;
        wr.left <= mon_left + tol
            && wr.top <= mon_top + tol
            && wr.right >= mon_left + mon_w - tol
            && wr.bottom >= mon_top + mon_h - tol
    }
}

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, FILETIME, HANDLE, HWND, LPARAM, POINT, RECT,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, RedrawWindow, HDC, HMONITOR,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, RDW_ALLCHILDREN, RDW_FRAME, RDW_INTERNALPAINT,
    RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, CreateEventW, CreateMutexW, GetCurrentThreadId, GetThreadTimes, OpenEventW,
    OpenThread, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    THREAD_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
    HWND_NOTOPMOST, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, SW_SHOW,
};

use crate::model::MonitorInfoItem;

const MONITORINFOF_PRIMARY: u32 = 1;
const WM_PAINT_MSG: u32 = 0x000F;

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

const MUTEX_NAME: &str = "Local\\MonoledSingleInstanceMutex";
const SHOW_EVENT_NAME: &str = "Local\\MonoledShowWindowEvent";

pub struct SingleInstanceGuard {
    mutex: HANDLE,
    show_event: HANDLE,
}

unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl SingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        unsafe {
            let mutex_w = to_wide(MUTEX_NAME);
            let mutex = CreateMutexW(std::ptr::null(), 1, mutex_w.as_ptr());
            if mutex.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(mutex);
                let ev_w = to_wide(SHOW_EVENT_NAME);
                let ev = OpenEventW(EVENT_MODIFY_STATE, 0, ev_w.as_ptr());
                if !ev.is_null() {
                    SetEvent(ev);
                    CloseHandle(ev);
                }
                return None;
            }
            let ev_w = to_wide(SHOW_EVENT_NAME);
            let show_event = CreateEventW(std::ptr::null(), 0, 0, ev_w.as_ptr());
            Some(Self { mutex, show_event })
        }
    }

    pub fn wait_show_requested(&self, timeout_ms: u32) -> bool {
        if self.show_event.is_null() {
            std::thread::sleep(std::time::Duration::from_millis(timeout_ms as u64));
            return false;
        }
        unsafe { WaitForSingleObject(self.show_event, timeout_ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.show_event.is_null() {
                CloseHandle(self.show_event);
            }
            if !self.mutex.is_null() {
                CloseHandle(self.mutex);
            }
        }
    }
}

pub fn get_foreground_hwnd() -> isize {
    unsafe { GetForegroundWindow() as isize }
}

pub fn is_window_visible(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { IsWindowVisible(hwnd as HWND) != 0 && IsIconic(hwnd as HWND) == 0 }
}

/// Moves a hidden window offscreen so eframe's unavoidable Frame-0 `set_visible(true)` never flashes.
pub fn park_hwnd_offscreen(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        SetWindowPos(
            hwnd as HWND,
            std::ptr::null_mut(),
            -32000,
            -32000,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Centers the window on the cursor monitor without revealing it (safe before Frame 0).
pub fn position_hwnd_on_cursor_monitor(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    unsafe {
        let mut rect = std::mem::zeroed();
        let (win_w, win_h) = if GetWindowRect(h, &mut rect) != 0 {
            ((rect.right - rect.left).max(400), (rect.bottom - rect.top).max(300))
        } else {
            (820, 580)
        };

        let mut pt = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            rcMonitor: std::mem::zeroed(),
            rcWork: std::mem::zeroed(),
            dwFlags: 0,
        };

        if !monitor.is_null() && GetMonitorInfoW(monitor, &mut mi) != 0 {
            let work = mi.rcWork;
            let work_w = (work.right - work.left).max(1);
            let work_h = (work.bottom - work.top).max(1);
            let x = work.left + ((work_w - win_w) / 2).max(0);
            let y_ideal = work.top + ((work_h - win_h) / 2).max(0);
            let y_min = work.top + 12;
            let y_max = (work.bottom - win_h - 12).max(y_min);
            let y = if win_h + 24 >= work_h {
                work.top
            } else {
                y_ideal.clamp(y_min, y_max)
            };
            SetWindowPos(
                h,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

pub fn show_hwnd_on_cursor_monitor(hwnd: isize, topmost: bool) {
    if hwnd == 0 {
        return;
    }
    position_hwnd_on_cursor_monitor(hwnd);
    let h = hwnd as HWND;
    unsafe {
        ShowWindow(h, SW_SHOW);
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetWindowPos(
            h,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        if !topmost {
            SetWindowPos(
                h,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
        }

        let fg_hwnd = GetForegroundWindow();
        let target_tid = GetWindowThreadProcessId(h, std::ptr::null_mut());
        let fg_tid = if !fg_hwnd.is_null() {
            GetWindowThreadProcessId(fg_hwnd, std::ptr::null_mut())
        } else {
            0
        };
        let attached = fg_tid != 0 && target_tid != 0 && fg_tid != target_tid
            && AttachThreadInput(target_tid, fg_tid, 1) != 0;
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached {
            let _ = AttachThreadInput(target_tid, fg_tid, 0);
        }
        let _ = RedrawWindow(
            h,
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN | RDW_INTERNALPAINT | RDW_UPDATENOW,
        );
    }
}

pub fn wake_hidden_hwnd(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        PostMessageW(hwnd as HWND, WM_PAINT_MSG, 0, 0);
    }
}

pub fn hide_hwnd(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        ShowWindow(hwnd as HWND, SW_HIDE);
    }
}

fn query_thread_cpu_100ns(thread: HANDLE) -> u64 {
    unsafe {
        let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        if GetThreadTimes(thread, &mut creation, &mut exit, &mut kernel, &mut user) == 0 {
            return 0;
        }
        let k = ((kernel.dwHighDateTime as u64) << 32) | (kernel.dwLowDateTime as u64);
        let u = ((user.dwHighDateTime as u64) << 32) | (user.dwLowDateTime as u64);
        k.saturating_add(u)
    }
}

pub fn spawn_hidden_poll_guard(
    hwnd: isize,
    is_visible: impl Fn() -> bool + Send + 'static,
    is_stopped: impl Fn() -> bool + Send + 'static,
) {
    if hwnd == 0 {
        return;
    }
    let ui_tid = unsafe { GetCurrentThreadId() };
    std::thread::spawn(move || {
        let thread_handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, ui_tid) };
        if thread_handle.is_null() {
            return;
        }

        let mut prev_cpu = query_thread_cpu_100ns(thread_handle);
        while !is_stopped() {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if is_stopped() {
                break;
            }
            let cur_cpu = query_thread_cpu_100ns(thread_handle);
            let delta = cur_cpu.saturating_sub(prev_cpu);
            prev_cpu = cur_cpu;

            if !is_visible() && !is_window_visible(hwnd) && delta > 400_000 {
                wake_hidden_hwnd(hwnd);
            }
        }

        unsafe {
            CloseHandle(thread_handle);
        }
    });
}

pub fn set_hwnd_topmost(hwnd: isize, topmost: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let z = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        SetWindowPos(hwnd as HWND, z, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
    }
}

pub fn apply_dwm_style(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(h, 20, &dark as *const i32 as *const _, 4);
        let corner: i32 = 2;
        let _ = DwmSetWindowAttribute(h, 33, &corner as *const i32 as *const _, 4);
        let border_color: u32 = 0x002A2727;
        let _ = DwmSetWindowAttribute(h, 34, &border_color as *const u32 as *const _, 4);
        SetWindowPos(
            h,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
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

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APP_VAL: &str = "Monoled";

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let key_w = to_wide(RUN_KEY);
        let val_w = to_wide(APP_VAL);
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, key_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut size: u32 = 0;
        let res = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        );
        RegCloseKey(hkey);
        res == 0 && size > 0
    }
}

pub fn set_autostart(enable: bool) -> Result<(), String> {
    // Resolve current_exe before opening registry handle so no handle leaks on error
    let cmd_opt = if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Some(format!("\"{}\" --minimized", exe.display()))
    } else {
        None
    };

    unsafe {
        let key_w = to_wide(RUN_KEY);
        let val_w = to_wide(APP_VAL);
        let mut hkey = std::ptr::null_mut();
        let open_res = RegOpenKeyExW(HKEY_CURRENT_USER, key_w.as_ptr(), 0, KEY_WRITE, &mut hkey);
        if open_res != 0 {
            return Err(format!("RegOpenKeyExW failed: {}", open_res));
        }

        let res = if let Some(cmd) = cmd_opt {
            let cmd_w = to_wide(&cmd);
            RegSetValueExW(
                hkey,
                val_w.as_ptr(),
                0,
                REG_SZ,
                cmd_w.as_ptr() as *const u8,
                (cmd_w.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(hkey, val_w.as_ptr())
        };

        RegCloseKey(hkey);
        if res == 0 || (!enable && res == 2) {
            Ok(())
        } else {
            Err(format!("Registry operation failed: {}", res))
        }
    }
}

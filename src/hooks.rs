//! Global Win32 hotkeys & system power/session watcher (lock screen, display off, sleep, shutdown).
//! Hotkeys are chosen to stay conflict-free alongside monobar, monomix, and monotrack.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};

use eframe::egui;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_DOWN,
    VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, TranslateMessage, MSG, WM_APP, WM_ENDSESSION, WM_HOTKEY,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

use crate::engine::{LedCmd, LedShared, UiEvent};
use crate::model::LedMode;
use crate::win_api::{to_wide, wake_hidden_hwnd};

const HK_POWER: i32 = 1;
const HK_POPUP: i32 = 2;
const HK_BR_UP: i32 = 3;
const HK_BR_DOWN: i32 = 4;
const HK_AMBILIGHT: i32 = 5;
const HK_MUSIC: i32 = 6;

const WM_APP_RELOAD_HOTKEYS: u32 = WM_APP + 1;
const WM_APP_SHUTDOWN: u32 = WM_APP + 2;

const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;

const PBT_APMSUSPEND: usize = 0x0004;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const PBT_POWERSETTINGCHANGE: usize = 0x8013;
const DEVICE_NOTIFY_WINDOW_HANDLE: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct WinGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// GUID_CONSOLE_DISPLAY_STATE = {6FE69556-704A-47A0-8F24-C28D936FDA47}
const GUID_CONSOLE_DISPLAY_STATE: WinGuid = WinGuid {
    data1: 0x6FE6_9556,
    data2: 0x704A,
    data3: 0x47A0,
    data4: [0x8F, 0x24, 0xC2, 0x8D, 0x93, 0x6F, 0xDA, 0x47],
};

#[repr(C)]
struct PowerBroadcastSetting {
    power_setting: WinGuid,
    data_length: u32,
    data: [u8; 1],
}

#[link(name = "wtsapi32")]
extern "system" {
    fn WTSRegisterSessionNotification(hwnd: HWND, dw_flags: u32) -> i32;
    fn WTSUnRegisterSessionNotification(hwnd: HWND) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterPowerSettingNotification(
        h_recipient: HWND,
        power_setting_guid: *const WinGuid,
        flags: u32,
    ) -> *mut c_void;
    fn UnregisterPowerSettingNotification(handle: *mut c_void) -> i32;
}

struct HookCtx {
    shared: Arc<LedShared>,
    cmd_tx: Sender<LedCmd>,
    egui_ctx: egui::Context,
    is_locked: AtomicBool,
    is_display_off: AtomicBool,
    is_sleeping: AtomicBool,
    sent_suspend: AtomicBool,
}

impl HookCtx {
    fn update_inactive_state(&self) {
        let inactive = self.is_locked.load(Ordering::Relaxed)
            || self.is_display_off.load(Ordering::Relaxed)
            || self.is_sleeping.load(Ordering::Relaxed);
        let was_suspended = self.sent_suspend.load(Ordering::Relaxed);

        if inactive && !was_suspended {
            self.sent_suspend.store(true, Ordering::Relaxed);
            let _ = self.cmd_tx.send(LedCmd::SystemSuspend {
                reason_shutdown: false,
            });
        } else if !inactive && was_suspended {
            self.sent_suspend.store(false, Ordering::Relaxed);
            let _ = self.cmd_tx.send(LedCmd::SystemResume);
        }
    }
}

static HOOK_CTX: OnceLock<HookCtx> = OnceLock::new();

pub fn spawn_hooks(shared: Arc<LedShared>, cmd_tx: Sender<LedCmd>, egui_ctx: egui::Context) {
    let _ = HOOK_CTX.get_or_init(|| HookCtx {
        shared: shared.clone(),
        cmd_tx,
        egui_ctx,
        is_locked: AtomicBool::new(false),
        is_display_off: AtomicBool::new(false),
        is_sleeping: AtomicBool::new(false),
        sent_suspend: AtomicBool::new(false),
    });

    std::thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls_name = to_wide("MonoledHookMsgWindow");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(hook_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: cls_name.as_ptr(),
        };
        RegisterClassW(&wc);

        // Hidden unshown top-level tool window (NOT HWND_MESSAGE) so Windows delivers
        // WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WM_QUERYENDSESSION, and WM_ENDSESSION.
        let title = to_wide("monoled_hooks");
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        shared.hook_hwnd.store(hwnd as isize, Ordering::Relaxed);
        apply_hotkeys(hwnd, &shared);

        let wts_ok = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) != 0;
        let disp_notify = RegisterPowerSettingNotification(
            hwnd,
            &GUID_CONSOLE_DISPLAY_STATE,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if shared.stop.load(Ordering::Relaxed) {
                break;
            }
        }

        if !disp_notify.is_null() {
            UnregisterPowerSettingNotification(disp_notify);
        }
        if wts_ok {
            WTSUnRegisterSessionNotification(hwnd);
        }
        unregister_all(hwnd);
        DestroyWindow(hwnd);
        shared.hook_hwnd.store(0, Ordering::Relaxed);
    });
}

pub fn reload_hotkeys(shared: &LedShared) {
    let hwnd = shared.hook_hwnd.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_APP_RELOAD_HOTKEYS, 0, 0);
        }
    }
}

pub fn shutdown_hooks(shared: &LedShared) {
    let hwnd = shared.hook_hwnd.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd as HWND, WM_APP_SHUTDOWN, 0, 0);
        }
    }
}

unsafe fn unregister_all(hwnd: HWND) {
    for id in [HK_POWER, HK_POPUP, HK_BR_UP, HK_BR_DOWN, HK_AMBILIGHT, HK_MUSIC] {
        let _ = UnregisterHotKey(hwnd, id);
    }
}

unsafe fn apply_hotkeys(hwnd: HWND, shared: &LedShared) {
    unregister_all(hwnd);
    let (enabled, flags) = shared
        .settings
        .lock()
        .map(|s| (s.hotkeys_enabled, s.hotkeys.clone()))
        .unwrap_or_default();
    if !enabled {
        return;
    }
    let ca = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
    let cas = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
    let mut failed: Vec<&'static str> = Vec::new();
    if flags.power && RegisterHotKey(hwnd, HK_POWER, ca, b'L' as u32) == 0 {
        failed.push("Ctrl+Alt+L");
    }
    if flags.popup && RegisterHotKey(hwnd, HK_POPUP, cas, b'L' as u32) == 0 {
        failed.push("Ctrl+Alt+Shift+L");
    }
    if flags.brightness {
        if RegisterHotKey(hwnd, HK_BR_UP, ca, VK_UP as u32) == 0 {
            failed.push("Ctrl+Alt+Up");
        }
        if RegisterHotKey(hwnd, HK_BR_DOWN, ca, VK_DOWN as u32) == 0 {
            failed.push("Ctrl+Alt+Down");
        }
    }
    if flags.ambilight && RegisterHotKey(hwnd, HK_AMBILIGHT, ca, b'E' as u32) == 0 {
        failed.push("Ctrl+Alt+E");
    }
    if flags.music && RegisterHotKey(hwnd, HK_MUSIC, ca, b'B' as u32) == 0 {
        failed.push("Ctrl+Alt+B");
    }
    if !failed.is_empty() {
        let lang = shared
            .settings
            .lock()
            .map(|s| s.lang)
            .unwrap_or_default();
        let msg = format!(
            "{}: {}",
            lang.pick("Хоткей занят", "Hotkey in use"),
            failed.join(", ")
        );
        shared.push_event(UiEvent::Toast(msg));
    }
}

unsafe extern "system" fn hook_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_APP_RELOAD_HOTKEYS {
        if let Some(hctx) = HOOK_CTX.get() {
            apply_hotkeys(hwnd, &hctx.shared);
        }
        return 0;
    }

    if msg == WM_APP_SHUTDOWN {
        PostQuitMessage(0);
        return 0;
    }

    if msg == WM_WTSSESSION_CHANGE {
        if let Some(hctx) = HOOK_CTX.get() {
            match wparam {
                WTS_SESSION_LOCK => {
                    hctx.is_locked.store(true, Ordering::Relaxed);
                    hctx.update_inactive_state();
                }
                WTS_SESSION_UNLOCK => {
                    hctx.is_locked.store(false, Ordering::Relaxed);
                    hctx.is_sleeping.store(false, Ordering::Relaxed);
                    hctx.update_inactive_state();
                }
                _ => {}
            }
        }
        return 0;
    }

    if msg == WM_POWERBROADCAST {
        if let Some(hctx) = HOOK_CTX.get() {
            match wparam {
                PBT_APMSUSPEND => {
                    hctx.is_sleeping.store(true, Ordering::Relaxed);
                    hctx.update_inactive_state();
                }
                PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                    hctx.is_sleeping.store(false, Ordering::Relaxed);
                    hctx.is_display_off.store(false, Ordering::Relaxed);
                    hctx.update_inactive_state();
                }
                PBT_POWERSETTINGCHANGE if lparam != 0 => {
                    let pbs = &*(lparam as *const PowerBroadcastSetting);
                    if pbs.power_setting == GUID_CONSOLE_DISPLAY_STATE && pbs.data_length >= 4 {
                        let state = *(pbs.data.as_ptr() as *const u32);
                        // 0 = Display Off, 1 = Display On, 2 = Dimmed
                        hctx.is_display_off.store(state == 0, Ordering::Relaxed);
                        hctx.update_inactive_state();
                    }
                }
                _ => {}
            }
        }
        return 1;
    }

    if msg == WM_QUERYENDSESSION {
        // Allow Windows shutdown cleanly; actual power-off runs in WM_ENDSESSION when confirmed
        return 1;
    }

    if msg == WM_ENDSESSION && wparam != 0 {
        if let Some(hctx) = HOOK_CTX.get() {
            let _ = hctx.cmd_tx.send(LedCmd::SystemSuspend {
                reason_shutdown: true,
            });
            // Brief wait so the BLE worker flushes the OFF packet before Windows terminates us
            std::thread::sleep(std::time::Duration::from_millis(260));
        }
        return 0;
    }

    if msg == WM_HOTKEY {
        if let Some(hctx) = HOOK_CTX.get() {
            let enabled = hctx
                .shared
                .settings
                .lock()
                .map(|s| s.hotkeys_enabled)
                .unwrap_or(true);
            if enabled {
                match wparam as i32 {
                    HK_POWER => {
                        let _ = hctx.cmd_tx.send(LedCmd::TogglePower);
                    }
                    HK_POPUP => {
                        let main_hwnd = hctx.shared.main_hwnd.load(Ordering::Relaxed);
                        hctx.shared
                            .push_event(UiEvent::TogglePopup { from_hotkey: true });
                        wake_hidden_hwnd(main_hwnd);
                        hctx.egui_ctx.request_repaint();
                    }
                    HK_BR_UP => {
                        let _ = hctx.cmd_tx.send(LedCmd::AdjustBrightness(15));
                    }
                    HK_BR_DOWN => {
                        let _ = hctx.cmd_tx.send(LedCmd::AdjustBrightness(-15));
                    }
                    HK_AMBILIGHT => {
                        let _ = hctx.cmd_tx.send(LedCmd::ToggleMode(LedMode::Ambilight));
                    }
                    HK_MUSIC => {
                        let _ = hctx.cmd_tx.send(LedCmd::ToggleMode(LedMode::Music));
                    }
                    _ => {}
                }
            }
        }
        return 0;
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

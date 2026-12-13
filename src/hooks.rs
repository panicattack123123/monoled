//! Global Win32 hotkeys chosen to stay conflict-free alongside monobar, monomix, and monotrack.

use std::sync::atomic::Ordering;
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
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WM_APP, WM_HOTKEY, WNDCLASSW,
};

use crate::engine::{LedCmd, LedShared, UiEvent};
use crate::model::LedMode;
use crate::win_api::{
    get_foreground_hwnd, hide_hwnd, is_window_visible, show_hwnd_on_cursor_monitor, to_wide,
};

const HK_POWER: i32 = 1;
const HK_POPUP: i32 = 2;
const HK_BR_UP: i32 = 3;
const HK_BR_DOWN: i32 = 4;
const HK_AMBILIGHT: i32 = 5;
const HK_MUSIC: i32 = 6;

const WM_APP_RELOAD_HOTKEYS: u32 = WM_APP + 1;
const WM_APP_SHUTDOWN: u32 = WM_APP + 2;

struct HookCtx {
    shared: Arc<LedShared>,
    cmd_tx: Sender<LedCmd>,
    egui_ctx: egui::Context,
}

static HOOK_CTX: OnceLock<HookCtx> = OnceLock::new();

pub fn spawn_hooks(shared: Arc<LedShared>, cmd_tx: Sender<LedCmd>, egui_ctx: egui::Context) {
    let _ = HOOK_CTX.get_or_init(|| HookCtx {
        shared: shared.clone(),
        cmd_tx,
        egui_ctx,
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

        let title = to_wide("monoled_hooks");
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        shared.hook_hwnd.store(hwnd as isize, Ordering::Relaxed);
        apply_hotkeys(hwnd, &shared);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if shared.stop.load(Ordering::Relaxed) {
                break;
            }
        }

        unregister_all(hwnd);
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
    if flags.power {
        let _ = RegisterHotKey(hwnd, HK_POWER, ca, b'L' as u32);
    }
    if flags.popup {
        let _ = RegisterHotKey(hwnd, HK_POPUP, cas, b'L' as u32);
    }
    if flags.brightness {
        let _ = RegisterHotKey(hwnd, HK_BR_UP, ca, VK_UP as u32);
        let _ = RegisterHotKey(hwnd, HK_BR_DOWN, ca, VK_DOWN as u32);
    }
    if flags.ambilight {
        let _ = RegisterHotKey(hwnd, HK_AMBILIGHT, ca, b'E' as u32);
    }
    if flags.music {
        let _ = RegisterHotKey(hwnd, HK_MUSIC, ca, b'B' as u32);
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
                        let fg = get_foreground_hwnd();
                        if is_window_visible(main_hwnd) && fg == main_hwnd {
                            hctx.shared.visible.store(false, Ordering::Relaxed);
                            hide_hwnd(main_hwnd);
                        } else {
                            hctx.shared.visible.store(true, Ordering::Relaxed);
                            let pinned = hctx.shared.pinned.load(Ordering::Relaxed);
                            show_hwnd_on_cursor_monitor(main_hwnd, pinned);
                            hctx.shared.push_event(UiEvent::ShowPopup);
                            hctx.egui_ctx.request_repaint();
                        }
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

#![windows_subsystem = "windows"]

mod ambilight;
mod audio;
mod ble;
mod engine;
mod hooks;
mod i18n;
mod model;
mod protocol;
mod tray;
mod ui;
mod win_api;

use std::sync::Arc;

use eframe::egui;
use engine::LedShared;
use i18n::Lang;
use model::LedSettings;
use ui::MonoledApp;
use win_api::SingleInstanceGuard;

fn enable_per_monitor_dpi() {
    #[link(name = "user32")]
    extern "system" {
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    }
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
    unsafe {
        let _ = SetProcessDpiAwarenessContext(-4isize);
    }
}

fn main() -> eframe::Result<()> {
    mono_core::updater::cleanup_old_update_files();
    enable_per_monitor_dpi();
    let args: Vec<String> = std::env::args().collect();
    let start_minimized = args.iter().any(|a| a == "--minimized");
    let force_en = args.iter().any(|a| a == "--lang-en");
    let wait_ble = args.iter().any(|a| a == "--wait-ble");
    let screenshot_path = args
        .windows(2)
        .find(|w| w[0] == "--screenshot")
        .map(|w| w[1].clone());
    let start_tab = args
        .windows(2)
        .find(|w| w[0] == "--tab")
        .map(|w| w[1].clone());

    let guard = match SingleInstanceGuard::acquire() {
        Some(g) => g,
        None => return Ok(()),
    };

    let mut settings = LedSettings::load();
    if force_en {
        settings.lang = Lang::En;
    }
    let shared = LedShared::new(settings, !start_minimized);

    let app_icon = Arc::new(egui::IconData {
        rgba: include_bytes!("../assets/icon_64.rgba").to_vec(),
        width: 64,
        height: 64,
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("mono.led")
            .with_icon(app_icon)
            .with_inner_size([820.0, 580.0])
            .with_min_inner_size([740.0, 500.0])
            .with_decorations(false)
            .with_transparent(false)
            .with_visible(false),
        ..Default::default()
    };

    eframe::run_native(
        "mono.led",
        options,
        Box::new(move |cc| {
            let mut app = MonoledApp::new(cc, shared, guard, start_minimized, screenshot_path, wait_ble);
            if let Some(ref t) = start_tab {
                app.set_initial_tab(t);
            }
            Ok(Box::new(app))
        }),
    )
}

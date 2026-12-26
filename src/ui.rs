use eframe::egui::{
    self, Align, Color32, ColorImage, FontFamily, FontId, Frame, Key, Layout, Margin, Rect,
    RichText, Rounding, Sense, Stroke, TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use mono_core::theme::{active_tokens, font_mono_medium, handle_frameless_resize, ThemeSync};
use mono_core::updater::UpdaterHandle;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::engine::{spawn_engine, LedCmd, LedShared, UiEvent};
use crate::hooks::{reload_hotkeys, shutdown_hooks, spawn_hooks};
use crate::i18n::Lang;
use crate::model::{
    AmbilightAlgo, AmbilightConfig, AmbilightZone, BleSnapshot, ColorPreset, LedMode, LedSettings,
    MonitorInfoItem, MusicStyle, SavedDevice, SwEffect,
};
use crate::protocol::{hsv_to_rgb, rgb_to_hsv, ChannelOrder, HARDWARE_EFFECTS};
use crate::tray::{AppTray, TrayAction};
use crate::win_api::{
    apply_dwm_style_for_theme, get_foreground_hwnd, hide_hwnd, hide_window_and_restore_focus,
    is_autostart_enabled, is_monitor_in_fullscreen, is_window_visible, monitor_for_hwnd,
    park_hwnd_offscreen, position_hwnd_on_cursor_monitor, set_autostart, set_hwnd_topmost,
    show_hwnd_noactivate_topmost, show_window_fullscreen_aware, wake_hidden_hwnd, MonitorTarget,
    RevealOptions, SingleInstanceGuard, WinEventFullscreenWatcher, WindowAnchor,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Light,
    Effects,
    Sync,
    Devices,
    Settings,
}

pub struct MonoledApp {
    shared: Arc<LedShared>,
    cmd_tx: Sender<LedCmd>,
    _instance_guard: Arc<SingleInstanceGuard>,
    _shutdown_listener: Option<mono_core::win::GracefulShutdownListener>,
    fs_watcher: WinEventFullscreenWatcher,
    shutdown_requested: Arc<AtomicBool>,
    tray: Option<AppTray>,
    updater: UpdaterHandle,
    theme: ThemeSync,
    hwnd: isize,
    tab: Tab,
    dwm_applied: bool,
    shown_at: Instant,
    startup_stage: u8,
    hide_after_first_frame: bool,
    was_visible: bool,
    pending_reveal: bool,
    repaint_burst: u8,
    prev_fg_hwnd: isize,
    temp_topmost: bool,
    ever_had_focus: bool,
    last_blur: Option<Instant>,
    reveal_from_hotkey: bool,
    hidden_by_fullscreen: bool,

    wheel_tex: Option<TextureHandle>,
    hex_buf: String,
    hex_synced_rgb: (u8, u8, u8),
    new_preset_name: String,
    renaming_addr: Option<String>,
    rename_buf: String,

    autostart_cached: bool,
    status_toast: Option<(String, Instant)>,
    last_tooltip_update: Option<Instant>,
    force_quit: bool,

    screenshot_path: Option<String>,
    screenshot_wait_ble: bool,
    screenshot_started: Instant,
    screenshot_requested: bool,
}

impl MonoledApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        shared: Arc<LedShared>,
        instance_guard: SingleInstanceGuard,
        start_minimized: bool,
        screenshot_path: Option<String>,
        screenshot_wait_ble: bool,
    ) -> Self {
        let theme = ThemeSync::load_and_apply(&cc.egui_ctx);

        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|h| match h.as_raw() {
                RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                _ => None,
            })
            .unwrap_or(0);

        shared.main_hwnd.store(hwnd, Ordering::Relaxed);
        if start_minimized {
            park_hwnd_offscreen(hwnd);
        } else {
            position_hwnd_on_cursor_monitor(hwnd);
            apply_dwm_style_for_theme(hwnd, theme.tokens.is_dark, theme.tokens.border_colorref());
        }

        // Re-enumerate monitors now that eframe/winit has enabled Per-Monitor DPI awareness
        shared.refresh_monitors();
        let cmd_tx = spawn_engine(shared.clone(), cc.egui_ctx.clone());
        spawn_hooks(shared.clone(), cmd_tx.clone(), cc.egui_ctx.clone());

        let (init_lang, init_rgb) = shared
            .settings
            .lock()
            .map(|s| (s.lang, (s.state.r, s.state.g, s.state.b)))
            .unwrap_or((Lang::En, (255, 20, 147)));

        let tray = if screenshot_path.is_none() && !crate::win_api::should_hide_tray() {
            AppTray::new(cc.egui_ctx.clone(), shared.clone(), cmd_tx.clone(), hwnd, init_lang).ok()
        } else {
            None
        };
        let updater = if screenshot_path.is_none() {
            let sh_en = shared.clone();
            let sh_stop = shared.clone();
            let sh_vis = shared.clone();
            let ctx_u = cc.egui_ctx.clone();
            UpdaterHandle::spawn(
                "panicattack123123/monoled",
                env!("CARGO_PKG_VERSION"),
                move || sh_en.settings.lock().map(|s| s.check_updates).unwrap_or(true),
                move || sh_stop.stop.load(Ordering::Relaxed),
                move || {
                    if sh_vis.visible.load(Ordering::Relaxed) {
                        ctx_u.request_repaint();
                    }
                },
            )
        } else {
            UpdaterHandle::disabled("panicattack123123/monoled", env!("CARGO_PKG_VERSION"))
        };
        let autostart_cached = is_autostart_enabled();

        let guard = Arc::new(instance_guard);
        {
            let g = guard.clone();
            let ctx = cc.egui_ctx.clone();
            let sh = shared.clone();
            std::thread::spawn(move || {
                while g.wait_show_until_stopped() {
                    if sh.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    sh.push_event(UiEvent::ShowPopup { from_hotkey: false });
                    wake_hidden_hwnd(hwnd);
                    ctx.request_repaint();
                }
            });
        }

        let fs_watcher = WinEventFullscreenWatcher::spawn(hwnd, false, {
            let sh = shared.clone();
            let ctx = cc.egui_ctx.clone();
            move |is_fs| {
                sh.push_event(UiEvent::FullscreenChanged(is_fs));
                wake_hidden_hwnd(hwnd);
                ctx.request_repaint();
            }
        });

        let wheel_tex = Some(build_color_wheel_texture(&cc.egui_ctx, 360));

        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let _shutdown_listener = mono_core::win::GracefulShutdownListener::spawn({
            let flag = shutdown_requested.clone();
            let ctx_s = cc.egui_ctx.clone();
            move || {
                flag.store(true, Ordering::SeqCst);
                wake_hidden_hwnd(hwnd);
                ctx_s.request_repaint();
            }
        });

        Self {
            shared,
            cmd_tx,
            _instance_guard: guard,
            _shutdown_listener,
            fs_watcher,
            shutdown_requested,
            tray,
            updater,
            theme,
            hwnd,
            tab: Tab::Light,
            dwm_applied: !start_minimized,
            shown_at: Instant::now(),
            startup_stage: 0,
            hide_after_first_frame: start_minimized,
            was_visible: !start_minimized,
            pending_reveal: false,
            repaint_burst: 2,
            prev_fg_hwnd: 0,
            temp_topmost: false,
            ever_had_focus: false,
            last_blur: None,
            reveal_from_hotkey: false,
            hidden_by_fullscreen: false,
            wheel_tex,
            hex_buf: format!("#{:02X}{:02X}{:02X}", init_rgb.0, init_rgb.1, init_rgb.2),
            hex_synced_rgb: init_rgb,
            new_preset_name: String::new(),
            renaming_addr: None,
            rename_buf: String::new(),
            autostart_cached,
            status_toast: None,
            last_tooltip_update: None,
            force_quit: false,
            screenshot_path,
            screenshot_wait_ble,
            screenshot_started: Instant::now(),
            screenshot_requested: false,
        }
    }

    pub fn set_initial_tab(&mut self, name: &str) {
        self.tab = match name.to_lowercase().as_str() {
            "effects" => Tab::Effects,
            "sync" | "ambilight" | "music" => Tab::Sync,
            "devices" => Tab::Devices,
            "settings" => Tab::Settings,
            _ => Tab::Light,
        };
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    fn reveal_now(&mut self, ctx: &egui::Context) {
        let pinned = self.shared.pinned.load(Ordering::Relaxed);
        self.theme.sync_now(ctx, self.hwnd);
        let out = show_window_fullscreen_aware(
            self.hwnd,
            RevealOptions {
                width_logical: 820.0,
                height_logical: 580.0,
                anchor: WindowAnchor::Center,
                monitor: if self.reveal_from_hotkey {
                    MonitorTarget::ActiveOrCursor
                } else {
                    MonitorTarget::Cursor
                },
                always_topmost: pinned,
                toolwindow: false,
            },
        );
        if out.prev_fg_hwnd != 0 {
            self.prev_fg_hwnd = out.prev_fg_hwnd;
        }
        self.temp_topmost = out.topmost_applied;
        self.ever_had_focus = out.focused;
        self.hidden_by_fullscreen = false;
        self.fs_watcher.set_active(pinned);
        apply_dwm_style_for_theme(
            self.hwnd,
            self.theme.tokens.is_dark,
            self.theme.tokens.border_colorref(),
        );
        self.shown_at = Instant::now();
        self.dwm_applied = true;
    }

    fn set_visible(&mut self, ctx: &egui::Context, show: bool) {
        self.set_visible_with_reason(ctx, show, false);
    }

    fn set_visible_with_reason(&mut self, ctx: &egui::Context, show: bool, from_blur: bool) {
        self.shared.visible.store(show, Ordering::Relaxed);
        if show {
            self.theme.sync_now(ctx, self.hwnd);
            if !self.was_visible || !is_window_visible(self.hwnd) {
                self.was_visible = true;
                self.pending_reveal = true;
                self.shown_at = Instant::now();
                self.dwm_applied = false;
                wake_hidden_hwnd(self.hwnd);
                ctx.request_repaint();
            } else {
                self.reveal_now(ctx);
                self.repaint_burst = 2;
                ctx.request_repaint();
            }
        } else {
            if from_blur {
                self.last_blur = Some(Instant::now());
            }
            self.was_visible = false;
            self.pending_reveal = false;
            self.ever_had_focus = false;
            self.hidden_by_fullscreen = false;
            self.fs_watcher.set_active(false);
            self.repaint_burst = 0;
            let prev = if from_blur {
                self.prev_fg_hwnd = 0;
                0
            } else {
                std::mem::take(&mut self.prev_fg_hwnd)
            };
            let drop_tm = std::mem::take(&mut self.temp_topmost)
                || !self.shared.pinned.load(Ordering::Relaxed);
            hide_window_and_restore_focus(self.hwnd, prev, drop_tm);
        }
    }

    fn quit_app(&mut self, ctx: &egui::Context) {
        self.force_quit = true;
        let _ = self.cmd_tx.send(LedCmd::Shutdown);
        self.shared.stop.store(true, Ordering::Relaxed);
        self._instance_guard.signal_waiter();
        shutdown_hooks(&self.shared);
        if self.screenshot_path.is_none() {
            let deadline = Instant::now() + Duration::from_millis(1200);
            while !self.shared.ble_shutdown_done.load(Ordering::Acquire)
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            self.shared.save_now();
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn handle_events_and_tray(&mut self, ctx: &egui::Context) {
        for ev in self.shared.drain_events() {
            match ev {
                UiEvent::ShowPopup { from_hotkey } => {
                    self.reveal_from_hotkey = from_hotkey;
                    self.set_visible(ctx, true);
                }
                UiEvent::TogglePopup { from_hotkey } => {
                    let currently_open = self.was_visible
                        && !self.hidden_by_fullscreen
                        && is_window_visible(self.hwnd)
                        && get_foreground_hwnd() == self.hwnd;
                    if currently_open {
                        self.set_visible(ctx, false);
                    } else {
                        let recently_blurred = !from_hotkey
                            && self
                                .last_blur
                                .map(|t| t.elapsed() < Duration::from_millis(220))
                                .unwrap_or(false);
                        if !recently_blurred {
                            self.reveal_from_hotkey = from_hotkey;
                            self.set_visible(ctx, true);
                        }
                    }
                }
                UiEvent::FullscreenChanged(is_fs) => {
                    let is_pinned = self.shared.pinned.load(Ordering::Relaxed);
                    if !is_pinned {
                        self.hidden_by_fullscreen = false;
                        self.fs_watcher.set_active(false);
                    } else if is_fs && self.was_visible && !self.hidden_by_fullscreen {
                        self.hidden_by_fullscreen = true;
                        set_hwnd_topmost(self.hwnd, false);
                        hide_hwnd(self.hwnd);
                    } else if !is_fs && self.hidden_by_fullscreen && self.was_visible {
                        self.hidden_by_fullscreen = false;
                        show_hwnd_noactivate_topmost(self.hwnd);
                        apply_dwm_style_for_theme(
                            self.hwnd,
                            self.theme.tokens.is_dark,
                            self.theme.tokens.border_colorref(),
                        );
                        self.repaint_burst = 2;
                        ctx.request_repaint();
                    }
                }
                UiEvent::Toast(msg) => self.show_toast(msg),
            }
        }

        let actions = if let Some(ref tray) = self.tray {
            tray.poll_actions()
        } else {
            Vec::new()
        };

        for action in actions {
            match action {
                TrayAction::OpenDataFolder => {
                    let dir = LedSettings::data_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("explorer").arg(dir).spawn();
                }
                TrayAction::Quit => {
                    self.quit_app(ctx);
                }
            }
        }

        if self
            .last_tooltip_update
            .map(|t| t.elapsed() >= Duration::from_secs(2))
            .unwrap_or(true)
        {
            self.last_tooltip_update = Some(Instant::now());
            if self.screenshot_path.is_none() {
                if crate::win_api::should_hide_tray() {
                    if self.tray.is_some() {
                        self.tray = None;
                    }
                } else if self.tray.is_none() {
                    let cur_lang = self
                        .shared
                        .settings
                        .lock()
                        .map(|s| s.lang)
                        .unwrap_or(Lang::En);
                    self.tray = AppTray::new(
                        ctx.clone(),
                        self.shared.clone(),
                        self.cmd_tx.clone(),
                        self.hwnd,
                        cur_lang,
                    )
                    .ok();
                }
            }
            if let Some(ref tray) = self.tray {
                let (lang, power, br, mode) = self
                    .shared
                    .settings
                    .lock()
                    .map(|s| (s.lang, s.state.power, s.state.brightness, s.state.mode))
                    .unwrap_or((Lang::En, false, 75, LedMode::Color));
                let conn = self.shared.snapshot.lock().map(|s| s.connected).unwrap_or(false);
                let mode_str = match mode {
                    LedMode::Ambilight => "Ambilight",
                    LedMode::Music => lang.pick("Звук", "Music"),
                    LedMode::HwEffect | LedMode::SwEffect => lang.pick("Эффект", "Effect"),
                    LedMode::Color => lang.pick("Цвет", "Color"),
                };
                let tip = if !conn {
                    format!("mono.led · {}", lang.pick("нет связи", "offline"))
                } else if !power {
                    format!("mono.led · {}", lang.pick("выкл", "off"))
                } else {
                    format!("mono.led · {}% · {}", br, mode_str)
                };
                tray.set_tooltip(&tip);
            }
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, snap: &BleSnapshot, settings: &LedSettings) {
        let th = self.theme.tokens;
        let lang = settings.lang;
        let is_pinned = self.shared.pinned.load(Ordering::Relaxed);
        let power = settings.state.power;
        let dot_col = if power {
            let (r, g, b) = snap.live_rgb;
            Color32::from_rgb(r, g, b)
        } else {
            th.muted
        };

        egui::TopBottomPanel::top("monoled_top")
            .frame(
                Frame::none()
                    .fill(th.bg)
                    .inner_margin(Margin::symmetric(16.0, 10.0))
                    .stroke(Stroke::new(1.0_f32, th.border)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Draggable brand area
                    let drag_resp = ui
                        .horizontal(|ui| {
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                            ui.painter().rect_filled(
                                dot_rect.shrink(1.0),
                                Rounding::same(3.0),
                                dot_col,
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("mono.led")
                                    .font(font_mono_medium(15.0))
                                    .color(th.text),
                            );
                        })
                        .response
                        .interact(Sense::drag());
                    if drag_resp.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }

                    ui.add_space(4.0);

                    // Compact quick power badge
                    let pwr_txt = if power {
                        format!("ON · {}%", settings.state.brightness)
                    } else {
                        "OFF".to_string()
                    };
                    let pwr_btn = egui::Button::new(
                        RichText::new(pwr_txt)
                            .font(FontId::new(10.5, FontFamily::Monospace))
                            .color(if power { th.text } else { th.muted }),
                    )
                    .fill(th.elevated)
                    .stroke(Stroke::new(
                        1.0_f32,
                        if power { th.border_strong } else { th.border },
                    ))
                    .rounding(Rounding::same(6.0))
                    .min_size(Vec2::new(0.0, 24.0));
                    if ui.add(pwr_btn).clicked() {
                        let _ = self.cmd_tx.send(LedCmd::TogglePower);
                    }

                    ui.add_space(8.0);

                    // Pill Tabs
                    let sync_active =
                        power && matches!(settings.state.mode, LedMode::Ambilight | LedMode::Music);
                    let sync_label = if sync_active {
                        match settings.state.mode {
                            LedMode::Ambilight => lang.pick("Синхр. (AMBI)", "Sync (AMBI)"),
                            LedMode::Music => lang.pick("Синхр. (BEAT)", "Sync (BEAT)"),
                            _ => lang.pick("Синхр.", "Sync"),
                        }
                    } else {
                        lang.pick("Синхр.", "Sync")
                    };

                    let tabs = [
                        (Tab::Light, lang.pick("Свет", "Light")),
                        (Tab::Effects, lang.pick("Эффекты", "Effects")),
                        (Tab::Sync, sync_label),
                        (Tab::Devices, lang.pick("Ленты", "Devices")),
                        (Tab::Settings, lang.pick("Настройки", "Settings")),
                    ];

                    for (tab, label) in tabs {
                        let active = self.tab == tab;
                        let btn = egui::Button::new(
                            RichText::new(label)
                                .font(FontId::new(12.0, FontFamily::Proportional))
                                .color(if active { th.accent_fg } else { th.muted }),
                        )
                        .fill(if active { th.accent } else { th.elevated })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if active { th.accent } else { th.border },
                        ))
                        .rounding(Rounding::same(th.radius_control))
                        .min_size(Vec2::new(0.0, 28.0));
                        if ui.add(btn).clicked() {
                            self.tab = tab;
                            if tab == Tab::Sync {
                                self.shared.refresh_monitors();
                            }
                        }
                    }

                    // Drag spacer + right controls (pin & hide)
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let hide_btn = egui::Button::new(
                            RichText::new("—")
                                .font(FontId::new(12.0, FontFamily::Monospace))
                                .color(th.muted),
                        )
                        .fill(th.elevated)
                        .stroke(Stroke::new(1.0_f32, th.border))
                        .rounding(Rounding::same(6.0))
                        .min_size(Vec2::new(28.0, 26.0));
                        if ui.add(hide_btn).clicked() {
                            self.set_visible(ctx, false);
                        }

                        let pin_btn = egui::Button::new(
                            RichText::new("pin")
                                .font(FontId::new(11.0, FontFamily::Monospace))
                                .color(if is_pinned { th.accent_fg } else { th.muted }),
                        )
                        .fill(if is_pinned { th.accent } else { th.elevated })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if is_pinned { th.accent } else { th.border },
                        ))
                        .rounding(Rounding::same(6.0))
                        .min_size(Vec2::new(36.0, 26.0));
                        if ui.add(pin_btn).clicked() {
                            let next = !is_pinned;
                            self.shared.pinned.store(next, Ordering::Relaxed);
                            self.fs_watcher.set_active(next);
                            if next {
                                let on_fs = monitor_for_hwnd(self.hwnd)
                                    .is_some_and(|m| is_monitor_in_fullscreen(m.hmonitor, self.hwnd));
                                if on_fs {
                                    self.hidden_by_fullscreen = true;
                                    set_hwnd_topmost(self.hwnd, false);
                                    hide_hwnd(self.hwnd);
                                } else {
                                    set_hwnd_topmost(self.hwnd, true);
                                }
                            } else {
                                self.hidden_by_fullscreen = false;
                                set_hwnd_topmost(self.hwnd, false);
                            }
                        }

                        // Interactive in-app updater badge
                        mono_core::widgets::update_badge_interactive(
                            ui,
                            &self.updater,
                            lang == Lang::Ru,
                            26.0,
                        );

                        // Remaining header drag handle
                        let avail = ui.available_size();
                        if avail.x > 16.0 {
                            let (_, drag_r) = ui.allocate_exact_size(
                                Vec2::new(avail.x, 24.0),
                                Sense::drag(),
                            );
                            if drag_r.drag_started() {
                                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                            }
                        }
                    });
                });
            });
    }

    // =========================================================================
    // TAB 1: LIGHT (Color Wheel, Brightness, Kelvin, Presets)
    // =========================================================================

    fn render_light_tab(&mut self, ui: &mut egui::Ui, snap: &BleSnapshot, settings: &LedSettings) {
        let th = self.theme.tokens;
        let lang = settings.lang;
        let st = &settings.state;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // First-run onboarding banner if no strips saved yet (clean for GitHub buddy!)
                if settings.devices.is_empty() {
                    mono_card(ui, |ui| {
                        ui.horizontal(|ui| {
                            let text_w = (ui.available_width() - 155.0).max(180.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(text_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.label(
                                        RichText::new(lang.pick(
                                            "ЛЕНТА ЕЩЁ НЕ ПОДКЛЮЧЕНА",
                                            "NO LED STRIP PAIRED YET",
                                        ))
                                        .font(FontId::new(10.5, FontFamily::Monospace))
                                        .color(th.muted),
                                    );
                                    ui.add_space(2.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(lang.pick(
                                                "Нажми «Сканировать», чтобы найти ELK-BLEDOM / Lotus Lantern поблизости.",
                                                "Click Scan to discover nearby ELK-BLEDOM / Lotus Lantern strips over Bluetooth LE.",
                                            ))
                                            .font(FontId::new(12.5, FontFamily::Proportional))
                                            .color(th.muted),
                                        )
                                        .wrap(),
                                    );
                                },
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if primary_pill_btn(
                                    ui,
                                    lang.pick("Сканировать BLE", "Scan Bluetooth"),
                                    !snap.scanning,
                                ) {
                                    self.tab = Tab::Devices;
                                    let _ = self.cmd_tx.send(LedCmd::ScanBle);
                                }
                            });
                        });
                    });
                    ui.add_space(10.0);
                }

                // Sync HEX input text when external state changes color
                let cur_rgb = (st.r, st.g, st.b);
                if cur_rgb != self.hex_synced_rgb {
                    self.hex_buf = format!("#{:02X}{:02X}{:02X}", st.r, st.g, st.b);
                    self.hex_synced_rgb = cur_rgb;
                }

                let total_w = ui.available_width();
                let left_w = 248.0_f32;
                let gap = 12.0_f32;
                let right_w =
                    (total_w - left_w - gap - 2.0 * ui.spacing().item_spacing.x).max(320.0);

                ui.horizontal_top(|ui| {
            // LEFT COLUMN: Color Wheel + HEX/RGB
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, ui.available_height()),
                Layout::top_down(Align::LEFT),
                |ui| {
                    mono_card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick("ЦВЕТ", "COLOR"))
                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                    .color(th.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let (sw_rect, _) =
                                    ui.allocate_exact_size(Vec2::new(14.0, 14.0), Sense::hover());
                                ui.painter().rect_filled(
                                    sw_rect,
                                    Rounding::same(4.0),
                                    Color32::from_rgb(st.r, st.g, st.b),
                                );
                                ui.painter().rect_stroke(
                                    sw_rect,
                                    Rounding::same(4.0),
                                    Stroke::new(1.0_f32, th.border_strong),
                                );
                            });
                        });
                        ui.add_space(8.0);

                        // Interactive Color Wheel
                        let wheel_size = 212.0;
                        ui.horizontal(|ui| {
                            let pad = ((ui.available_width() - wheel_size) * 0.5).max(0.0);
                            if pad > 0.0 {
                                ui.add_space(pad);
                            }
                            if let Some((nr, ng, nb, commit)) = self.render_color_wheel(
                                ui,
                                wheel_size,
                                (st.r, st.g, st.b),
                            ) {
                                let _ = self.cmd_tx.send(LedCmd::SetColor {
                                    r: nr,
                                    g: ng,
                                    b: nb,
                                    stream: !commit,
                                });
                            }
                        });

                        ui.add_space(10.0);

                        // HEX input row
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("HEX")
                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                    .color(th.muted),
                            );
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.hex_buf)
                                    .font(FontId::new(12.5, FontFamily::Monospace))
                                    .desired_width(ui.available_width() - 4.0)
                                    .margin(Margin::symmetric(8.0, 5.0)),
                            );
                            if resp.lost_focus() {
                                if let Some((r, g, b)) = parse_hex_color(&self.hex_buf) {
                                    if (r, g, b) != (st.r, st.g, st.b) {
                                        self.hex_synced_rgb = (r, g, b);
                                        let _ = self.cmd_tx.send(LedCmd::SetColor {
                                            r,
                                            g,
                                            b,
                                            stream: false,
                                        });
                                    }
                                }
                            }
                        });

                        ui.add_space(6.0);

                        // R / G / B drag values
                        let mut r_v = st.r;
                        let mut g_v = st.g;
                        let mut b_v = st.b;
                        let mut rgb_changed = false;
                        ui.scope(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.spacing_mut().interact_size.x = 28.0;
                            ui.columns(3, |cols| {
                                for (idx, (lbl, val)) in
                                    [("R", &mut r_v), ("G", &mut g_v), ("B", &mut b_v)]
                                        .into_iter()
                                        .enumerate()
                                {
                                    Frame::none()
                                        .fill(th.elevated)
                                        .stroke(Stroke::new(1.0_f32, th.border))
                                        .rounding(Rounding::same(6.0))
                                        .inner_margin(Margin::symmetric(5.0, 4.0))
                                        .show(&mut cols[idx], |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(lbl)
                                                        .font(FontId::new(
                                                            10.5,
                                                            FontFamily::Monospace,
                                                        ))
                                                        .color(th.muted),
                                                );
                                                if ui
                                                    .add(
                                                        egui::DragValue::new(val)
                                                            .range(0..=255)
                                                            .speed(1.0),
                                                    )
                                                    .changed()
                                                {
                                                    rgb_changed = true;
                                                }
                                            });
                                        });
                                }
                            });
                        });
                        if rgb_changed {
                            let _ = self.cmd_tx.send(LedCmd::SetColor {
                                r: r_v,
                                g: g_v,
                                b: b_v,
                                stream: false,
                            });
                        }
                    });
                },
            );

            ui.add_space(gap);

            // RIGHT COLUMN: Status+Power, Brightness, Temperature, Presets
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, ui.available_height()),
                Layout::top_down(Align::LEFT),
                |ui| {
                    // Status & Power Strip
                    mono_card(ui, |ui| {
                        ui.horizontal(|ui| {
                            let status_col = if snap.connected {
                                th.ok
                            } else if snap.connecting {
                                th.warn
                            } else {
                                th.muted
                            };
                            let (dot_r, _) =
                                ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(dot_r.center(), 3.5, status_col);

                            let conn_txt = if snap.connected {
                                let names: Vec<&str> = snap
                                    .devices
                                    .iter()
                                    .filter(|d| d.connected)
                                    .map(|d| d.name.as_str())
                                    .collect();
                                if names.len() > 1 {
                                    format!(
                                        "{} ({})",
                                        lang.pick("Подключено", "Connected"),
                                        names.len()
                                    )
                                } else {
                                    names
                                        .first()
                                        .copied()
                                        .unwrap_or(lang.pick("Подключено", "Connected"))
                                        .to_string()
                                }
                            } else if snap.connecting {
                                lang.pick("Подключение…", "Connecting…").to_string()
                            } else {
                                lang.pick("Нет связи", "Disconnected").to_string()
                            };
                            ui.label(
                                RichText::new(conn_txt)
                                    .font(FontId::new(13.0, FontFamily::Proportional))
                                    .color(th.text)
                                    .strong(),
                            );

                            if snap.sleep_remaining_secs > 0 {
                                ui.add_space(4.0);
                                mini_tag(ui, &format_timer_short(snap.sleep_remaining_secs));
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let label = if st.power {
                                    lang.pick("Вкл", "ON")
                                } else {
                                    lang.pick("Выкл", "OFF")
                                };
                                let pbtn = egui::Button::new(
                                    RichText::new(label)
                                        .font(FontId::new(12.0, FontFamily::Monospace))
                                        .color(if st.power { th.accent_fg } else { th.muted })
                                        .strong(),
                                )
                                .fill(if st.power { th.accent } else { th.elevated })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if st.power { th.accent } else { th.border_strong },
                                ))
                                .rounding(Rounding::same(th.radius_control))
                                .min_size(Vec2::new(62.0, 28.0));
                                if ui.add(pbtn).clicked() {
                                    let _ = self.cmd_tx.send(LedCmd::TogglePower);
                                }

                                if !snap.connected && !settings.devices.is_empty() {
                                    if ghost_btn(
                                        ui,
                                        lang.pick("Подключить", "Reconnect"),
                                        !snap.connecting,
                                    ) {
                                        let _ = self.cmd_tx.send(LedCmd::ConnectAll);
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(10.0);

                    // Brightness & Color Temperature Card
                    mono_card(ui, |ui| {
                        // Brightness
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick("ЯРКОСТЬ", "BRIGHTNESS"))
                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                    .color(th.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{}%", st.brightness))
                                        .font(FontId::new(12.5, FontFamily::Monospace))
                                        .color(th.text),
                                );
                            });
                        });
                        let mut br_f = st.brightness as f32 / 100.0;
                        let sw = ui.available_width();
                        let (br_changed, br_released) =
                            monochrome_slider(ui, &mut br_f, sw, None);
                        if br_changed || br_released {
                            let val = (br_f * 100.0).round().clamp(1.0, 100.0) as u8;
                            let _ = self.cmd_tx.send(LedCmd::SetBrightness {
                                value: val,
                                stream: !br_released,
                            });
                        }

                        ui.add_space(8.0);

                        // Color Temperature
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick("ТЕМПЕРАТУРА БЕЛОГО", "COLOR TEMPERATURE"))
                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                    .color(th.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{} K", st.kelvin))
                                        .font(FontId::new(12.5, FontFamily::Monospace))
                                        .color(th.text),
                                );
                            });
                        });
                        let mut kv_f = ((st.kelvin as f32 - 1800.0) / (9000.0 - 1800.0)).clamp(0.0, 1.0);
                        let (kv_changed, kv_released) =
                            monochrome_slider(ui, &mut kv_f, sw, Some((Color32::from_rgb(255, 165, 85), Color32::from_rgb(195, 224, 255))));
                        if kv_changed || kv_released {
                            let k = (1800.0 + kv_f * (9000.0 - 1800.0)).round() as u32;
                            let k = (k / 100) * 100;
                            let _ = self.cmd_tx.send(LedCmd::SetKelvin {
                                kelvin: k,
                                stream: !kv_released,
                            });
                        }
                    });

                    ui.add_space(10.0);

                    // Presets Card
                    mono_card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(lang.pick("ПРЕСЕТЫ", "PRESETS"))
                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                    .color(th.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ghost_btn(ui, lang.pick("+ Сохранить", "+ Save"), true) {
                                    let name = if self.new_preset_name.trim().is_empty() {
                                        format!("#{:02X}{:02X}{:02X}", st.r, st.g, st.b)
                                    } else {
                                        self.new_preset_name.trim().to_string()
                                    };
                                    if let Ok(mut s) = self.shared.settings.lock() {
                                        let id = format!(
                                            "custom-{}",
                                            std::time::SystemTime::now()
                                                .duration_since(std::time::UNIX_EPOCH)
                                                .map(|d| d.as_millis())
                                                .unwrap_or(0)
                                        );
                                        s.presets.push(ColorPreset {
                                            id,
                                            name: name.clone(),
                                            r: st.r,
                                            g: st.g,
                                            b: st.b,
                                            brightness: st.brightness,
                                            builtin: false,
                                        });
                                        s.save();
                                    }
                                    self.new_preset_name.clear();
                                    self.show_toast(lang.pick("Пресет сохранён", "Preset saved"));
                                }
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.new_preset_name)
                                        .hint_text(lang.pick("Имя пресета…", "Preset name…"))
                                        .font(FontId::new(11.5, FontFamily::Proportional))
                                        .desired_width(115.0)
                                        .margin(Margin::symmetric(7.0, 4.0)),
                                );
                            });
                        });
                        ui.add_space(8.0);

                        let mut delete_id: Option<String> = None;
                        let presets = settings.presets.clone();
                        let col_count = 3usize;
                        let rows = presets.len().div_ceil(col_count);
                        for r_idx in 0..rows {
                            ui.columns(col_count, |cols| {
                                for c_idx in 0..col_count {
                                    let i = r_idx * col_count + c_idx;
                                    if let Some(p) = presets.get(i) {
                                        let col = Color32::from_rgb(p.r, p.g, p.b);
                                        let active = st.power
                                            && st.mode == LedMode::Color
                                            && st.r == p.r
                                            && st.g == p.g
                                            && st.b == p.b;
                                        let mut apply_clicked = false;
                                        Frame::none()
                                            .fill(th.elevated)
                                            .stroke(Stroke::new(
                                                1.0_f32,
                                                if active { th.text } else { th.border },
                                            ))
                                            .rounding(Rounding::same(th.radius_control))
                                            .inner_margin(Margin::symmetric(8.0, 6.0))
                                            .show(&mut cols[c_idx], |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.horizontal(|ui| {
                                                    let (dr, dr_resp) = ui.allocate_exact_size(
                                                        Vec2::splat(11.0),
                                                        Sense::click(),
                                                    );
                                                    ui.painter().circle_filled(dr.center(), 5.0, col);
                                                    if dr_resp.clicked() {
                                                        apply_clicked = true;
                                                    }

                                                    let lbl_w = (ui.available_width()
                                                        - if p.builtin { 0.0 } else { 20.0 })
                                                    .max(20.0);
                                                    let lbl_resp = ui
                                                        .allocate_ui_with_layout(
                                                            Vec2::new(lbl_w, 16.0),
                                                            Layout::left_to_right(Align::Center),
                                                            |ui| {
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        RichText::new(&p.name)
                                                                            .font(FontId::new(
                                                                                11.5,
                                                                                FontFamily::Proportional,
                                                                            ))
                                                                            .color(th.text),
                                                                    )
                                                                    .truncate()
                                                                    .selectable(false),
                                                                )
                                                            },
                                                        )
                                                        .response
                                                        .interact(Sense::click());
                                                    if lbl_resp.clicked() {
                                                        apply_clicked = true;
                                                    }

                                                    if !p.builtin {
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                if ui
                                                                    .add(
                                                                        egui::Button::new(
                                                                            RichText::new("×")
                                                                                .color(th.muted)
                                                                                .size(12.0),
                                                                        )
                                                                        .frame(false),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    delete_id = Some(p.id.clone());
                                                                }
                                                            },
                                                        );
                                                    }
                                                });
                                            });
                                        if apply_clicked && delete_id.is_none() {
                                            let _ = self.cmd_tx.send(LedCmd::ApplyPreset {
                                                r: p.r,
                                                g: p.g,
                                                b: p.b,
                                                brightness: p.brightness,
                                            });
                                        }
                                    }
                                }
                            });
                            ui.add_space(6.0);
                        }

                        if let Some(pid) = delete_id {
                            if let Ok(mut s) = self.shared.settings.lock() {
                                s.presets.retain(|p| p.id != pid);
                                s.save();
                            }
                        }
                    });
                },
            );
        });
            });
    }

    // =========================================================================
    // TAB 2: EFFECTS (Smooth Software Animations + 22 Hardware Modes)
    // =========================================================================

    fn render_effects_tab(&mut self, ui: &mut egui::Ui, settings: &LedSettings) {
        let th = self.theme.tokens;
        let lang = settings.lang;
        let st = &settings.state;

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // Smooth Software Animations
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    let left_w = (ui.available_width() - 255.0).max(200.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new(lang.pick("ПЛАВНЫЕ АНИМАЦИИ", "SMOOTH ANIMATIONS"))
                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                    .color(th.muted),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(lang.pick(
                                        "Работают поверх живого Bluetooth-канала — без ступенек",
                                        "Streamed live over BLE for silky transitions",
                                    ))
                                    .font(FontId::new(11.5, FontFamily::Proportional))
                                    .color(th.muted),
                                )
                                .wrap(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{}%", st.sw_speed))
                                .font(FontId::new(12.0, FontFamily::Monospace))
                                .color(th.text),
                        );
                        let mut sp_f = (st.sw_speed as f32 - 5.0) / 95.0;
                        let (ch, rel) = monochrome_slider(ui, &mut sp_f, 130.0, None);
                        if ch || rel {
                            let v = (5.0 + sp_f * 95.0).round().clamp(5.0, 100.0) as u8;
                            let _ = self.cmd_tx.send(LedCmd::SetSwSpeed(v));
                        }
                        ui.label(
                            RichText::new(lang.pick("Скорость", "Speed"))
                                .font(FontId::new(11.0, FontFamily::Proportional))
                                .color(th.muted),
                        );
                    });
                });

                ui.add_space(10.0);

                for row in 0..3 {
                    ui.columns(2, |cols| {
                        for col in 0..2 {
                            let ef = SwEffect::ALL[row * 2 + col];
                            let active =
                                st.power && st.mode == LedMode::SwEffect && st.sw_effect == ef;
                            let fill = if active { th.accent } else { th.elevated };
                            let stroke = if active { th.accent } else { th.border };
                            let title_col = if active { th.accent_fg } else { th.text };
                            let desc_col = if active {
                                Color32::from_rgba_unmultiplied(
                                    th.accent_fg.r(),
                                    th.accent_fg.g(),
                                    th.accent_fg.b(),
                                    195,
                                )
                            } else {
                                th.muted
                            };

                            let resp = Frame::none()
                                .fill(fill)
                                .stroke(Stroke::new(1.0_f32, stroke))
                                .rounding(Rounding::same(th.radius_control))
                                .inner_margin(Margin::symmetric(12.0, 9.0))
                                .show(&mut cols[col], |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(ef.title(lang))
                                            .font(FontId::new(12.5, FontFamily::Proportional))
                                            .color(title_col)
                                            .strong(),
                                    );
                                    ui.label(
                                        RichText::new(ef.desc(lang))
                                            .font(FontId::new(11.0, FontFamily::Proportional))
                                            .color(desc_col),
                                    );
                                })
                                .response
                                .interact(Sense::click());
                            if resp.clicked() {
                                let _ = self.cmd_tx.send(LedCmd::SetSwEffect(ef));
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
            });

            ui.add_space(12.0);

            // Built-in Lotus Lantern Hardware Modes
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    let left_w = (ui.available_width() - 255.0).max(200.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new(lang.pick(
                                    "ВСТРОЕННЫЕ РЕЖИМЫ КОНТРОЛЛЕРА (LOTUS LANTERN)",
                                    "HARDWARE CONTROLLER MODES (LOTUS LANTERN)",
                                ))
                                .font(FontId::new(10.5, FontFamily::Monospace))
                                .color(th.muted),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(lang.pick(
                                        "Работают автономно в чипе ленты — даже при выключенном ПК",
                                        "Executed on the strip controller itself — runs even when PC is off",
                                    ))
                                    .font(FontId::new(11.5, FontFamily::Proportional))
                                    .color(th.muted),
                                )
                                .wrap(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{}%", st.hw_speed))
                                .font(FontId::new(12.0, FontFamily::Monospace))
                                .color(th.text),
                        );
                        let mut sp_f = st.hw_speed as f32 / 100.0;
                        let (ch, rel) = monochrome_slider(ui, &mut sp_f, 130.0, None);
                        if rel {
                            let v = (sp_f * 100.0).round().clamp(0.0, 100.0) as u8;
                            let _ = self.cmd_tx.send(LedCmd::SetHwSpeed(v));
                        } else if ch {
                            if let Ok(mut s) = self.shared.settings.lock() {
                                s.state.hw_speed = (sp_f * 100.0).round().clamp(0.0, 100.0) as u8;
                            }
                        }
                        ui.label(
                            RichText::new(lang.pick("Скорость", "Speed"))
                                .font(FontId::new(11.0, FontFamily::Proportional))
                                .color(th.muted),
                        );
                    });
                });

                ui.add_space(10.0);

                let cols_n = 3usize;
                let rows = HARDWARE_EFFECTS.len().div_ceil(cols_n);
                for r_idx in 0..rows {
                    ui.columns(cols_n, |cols| {
                        for c_idx in 0..cols_n {
                            let idx = r_idx * cols_n + c_idx;
                            if let Some(ef) = HARDWARE_EFFECTS.get(idx) {
                                let active = st.power
                                    && st.mode == LedMode::HwEffect
                                    && st.hw_effect == ef.code;
                                let btn = egui::Button::new(
                                    RichText::new(ef.name(lang))
                                        .font(FontId::new(11.5, FontFamily::Proportional))
                                        .color(if active { th.accent_fg } else { th.text }),
                                )
                                .fill(if active { th.accent } else { th.elevated })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if active { th.accent } else { th.border },
                                ))
                                .rounding(Rounding::same(th.radius_control))
                                .min_size(Vec2::new(cols[c_idx].available_width(), 30.0));
                                if cols[c_idx].add(btn).clicked() {
                                    let _ = self.cmd_tx.send(LedCmd::SetHwEffect(ef.code));
                                }
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
            });
        });
    }

    // =========================================================================
    // TAB 3: SYNC (Tier-1 Ambilight + WASAPI Loopback FFT Music Sync)
    // =========================================================================

    fn render_sync_tab(&mut self, ui: &mut egui::Ui, snap: &BleSnapshot, settings: &LedSettings) {
        let th = self.theme.tokens;
        let lang = settings.lang;
        let st = &settings.state;
        let ambi_on = st.power && st.mode == LedMode::Ambilight;
        let music_on = st.power && st.mode == LedMode::Music;
        let monitors: Vec<MonitorInfoItem> = self
            .shared
            .monitors
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // === TIER-1 AMBILIGHT CARD ===
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    // Live color preview tile
                    let (orb_rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                    let preview_col = if ambi_on {
                        Color32::from_rgb(snap.live_rgb.0, snap.live_rgb.1, snap.live_rgb.2)
                    } else {
                        th.elevated
                    };
                    ui.painter()
                        .rect_filled(orb_rect, Rounding::same(th.radius_control), preview_col);
                    ui.painter().rect_stroke(
                        orb_rect,
                        Rounding::same(th.radius_control),
                        Stroke::new(1.0_f32, if ambi_on { th.text } else { th.border_strong }),
                    );

                    ui.add_space(6.0);
                    let hdr_w = (ui.available_width() - 120.0).max(180.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(hdr_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.pick(
                                        "AMBILIGHT · СИНХРОНИЗАЦИЯ С ЭКРАНОМ",
                                        "AMBILIGHT · SCREEN SYNC",
                                    ))
                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                    .color(th.text)
                                    .strong(),
                                );
                                mini_tag(ui, "Ctrl+Alt+E");
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(lang.pick(
                                        "Oklab-кластеризация фона (<0.5 мс/кадр) · отсечение HUD/полос · калибровка LED",
                                        "Oklab background clustering (<0.5 ms/frame) · HUD/bar rejection · LED white balance",
                                    ))
                                    .font(FontId::new(11.5, FontFamily::Proportional))
                                    .color(th.muted),
                                )
                                .wrap(),
                            );
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let txt = if ambi_on {
                            lang.pick("Остановить", "Stop")
                        } else {
                            lang.pick("Запустить", "Start")
                        };
                        if primary_toggle_btn(ui, txt, ambi_on) {
                            let _ = self.cmd_tx.send(LedCmd::ToggleMode(LedMode::Ambilight));
                        }
                    });
                });

                ui.add_space(10.0);

                // Zone picker row
                let mut ambi = settings.ambilight.clone();
                let mut ambi_changed = false;

                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(lang.pick("Зона:", "Zone:"))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(th.muted),
                    );
                    for z in AmbilightZone::ALL {
                        if pill_option(ui, z.label(lang), ambi.zone == z) {
                            ambi.zone = z;
                            ambi_changed = true;
                        }
                    }
                });

                ui.add_space(6.0);

                // Algorithm + Monitor row
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(lang.pick("Режим:", "Algo:"))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(th.muted),
                    );
                    for a in AmbilightAlgo::ALL {
                        if pill_option_hint(ui, a.label(lang), ambi.algo == a, a.tooltip(lang)) {
                            ambi.algo = a;
                            ambi_changed = true;
                        }
                    }

                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(lang.pick("Монитор:", "Display:"))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(th.muted),
                    );
                    if pill_option(ui, lang.pick("Основной", "Primary"), ambi.monitor_index == -1) {
                        ambi.monitor_index = -1;
                        ambi_changed = true;
                    }
                    if monitors.len() > 1 {
                        if pill_option(ui, lang.pick("Все", "All"), ambi.monitor_index == -2) {
                            ambi.monitor_index = -2;
                            ambi_changed = true;
                        }
                        for m in &monitors {
                            let lbl = format!("#{}", m.index + 1);
                            if pill_option(ui, &lbl, ambi.monitor_index == m.index) {
                                ambi.monitor_index = m.index;
                                ambi_changed = true;
                            }
                        }
                    }
                });

                ui.add_space(6.0);

                // Smart Filters + Defaults Reset row
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.pick("Фильтры:", "Filters:"))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(th.muted),
                    );
                    if pill_option_hint(
                        ui,
                        lang.pick("Чёрные полосы", "Skip black bars"),
                        ambi.ignore_black_bars,
                        lang.pick(
                            "Обрезает киношные чёрные полосы 21:9 и 4:3, не ломая тёмные сцены внутри кадра",
                            "Crops 21:9 letterbox and 4:3 pillarbox bars while preserving dark scenes",
                        ),
                    ) {
                        ambi.ignore_black_bars = !ambi.ignore_black_bars;
                        ambi_changed = true;
                    }
                    if pill_option_hint(
                        ui,
                        lang.pick("Без панели задач", "Skip taskbar"),
                        ambi.ignore_taskbar,
                        lang.pick(
                            "Исключает панель задач Windows вне полноэкранного режима, чтобы иконки не красили свет",
                            "Excludes Windows taskbar outside fullscreen so pinned icons don't tint the room",
                        ),
                    ) {
                        ambi.ignore_taskbar = !ambi.ignore_taskbar;
                        ambi_changed = true;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ghost_btn(ui, lang.pick("По умолчанию", "Defaults"), true) {
                            let keep_mon = ambi.monitor_index;
                            let (wr, wg, wb, wall) =
                                (ambi.wb_r, ambi.wb_g, ambi.wb_b, ambi.wb_apply_all);
                            ambi = AmbilightConfig::default();
                            ambi.monitor_index = keep_mon;
                            ambi.wb_r = wr;
                            ambi.wb_g = wg;
                            ambi.wb_b = wb;
                            ambi.wb_apply_all = wall;
                            ambi_changed = true;
                        }
                    });
                });

                ui.add_space(10.0);

                // Sliders 2-column with clean center gutter
                let col_gap = 20.0_f32;
                let col_w = ((ui.available_width() - col_gap - 2.0 * ui.spacing().item_spacing.x) * 0.5).max(160.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(col_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            // FPS
                            let mut fps_f = (ambi.fps as f32 - 4.0) / 20.0;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Частота (FPS)", "Refresh Rate (FPS)"),
                                &format!("{} Hz", ambi.fps),
                                &mut fps_f,
                            ) {
                                ambi.fps = (4.0 + fps_f * 20.0).round().clamp(4.0, 24.0) as u8;
                                ambi_changed = true;
                            }
                            ui.add_space(6.0);

                            // Saturation
                            let mut sat_f = (ambi.saturation_boost - 0.8) / 1.4;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Насыщенность", "Saturation Boost"),
                                &format!("{:.2}x", ambi.saturation_boost),
                                &mut sat_f,
                            ) {
                                ambi.saturation_boost = (0.8 + sat_f * 1.4).clamp(0.8, 2.2);
                                ambi_changed = true;
                            }
                            ui.add_space(6.0);

                            // Dark floor
                            let mut min_f = ambi.min_brightness as f32 / 50.0;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Мин. яркость в темноте", "Dark Scene Floor"),
                                &format!("{}%", ambi.min_brightness),
                                &mut min_f,
                            ) {
                                ambi.min_brightness = (min_f * 50.0).round().clamp(0.0, 50.0) as u8;
                                ambi_changed = true;
                            }
                        },
                    );

                    ui.add_space(col_gap);

                    ui.allocate_ui_with_layout(
                        Vec2::new(col_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            // Smoothing
                            let mut sm_f = (ambi.smoothing - 0.05) / 0.83;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Плавность переходов", "Transition Smoothing"),
                                &format!("{}%", (ambi.smoothing * 100.0).round() as u32),
                                &mut sm_f,
                            ) {
                                ambi.smoothing = (0.05 + sm_f * 0.83).clamp(0.05, 0.88);
                                ambi_changed = true;
                            }
                            ui.add_space(6.0);

                            // LED Gamma
                            let mut gm_f = (ambi.gamma - 0.6) / 1.8;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Гамма LED (точность цвета)", "LED Gamma Correction"),
                                &format!("{:.2}", ambi.gamma),
                                &mut gm_f,
                            ) {
                                ambi.gamma = (0.6 + gm_f * 1.8).clamp(0.6, 2.4);
                                ambi_changed = true;
                            }
                        },
                    );
                });

                // Subtle divider + LED White Balance / Color Calibration section
                ui.add_space(10.0);
                let (sep_rect, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                ui.painter().rect_filled(sep_rect, Rounding::ZERO, th.border);
                ui.add_space(8.0);

                let mut wb_changed = false;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.pick(
                            "КАЛИБРОВКА ЛЕНТЫ (БАЛАНС БЕЛОГО)",
                            "LED WHITE BALANCE CALIBRATION",
                        ))
                        .font(FontId::new(10.0, FontFamily::Monospace))
                        .color(th.muted),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let is_warm = (ambi.wb_r - 1.0).abs() < 0.02
                            && (ambi.wb_g - 0.72).abs() < 0.02
                            && (ambi.wb_b - 0.52).abs() < 0.02;
                        let is_5050 = (ambi.wb_r - 1.0).abs() < 0.02
                            && (ambi.wb_g - 0.78).abs() < 0.02
                            && (ambi.wb_b - 0.65).abs() < 0.02;
                        let is_flat = (ambi.wb_r - 1.0).abs() < 0.02
                            && (ambi.wb_g - 1.0).abs() < 0.02
                            && (ambi.wb_b - 1.0).abs() < 0.02;

                        if pill_option_hint(
                            ui,
                            lang.pick("Все режимы", "All modes"),
                            ambi.wb_apply_all,
                            lang.pick(
                                "Применять баланс белого также к вкладкам Свет, Эффекты и Цветомузыка",
                                "Also apply white balance to Light, Kelvin, Presets, Effects, and Music Sync",
                            ),
                        ) {
                            ambi.wb_apply_all = !ambi.wb_apply_all;
                            ambi_changed = true;
                            wb_changed = true;
                        }
                        if pill_option_hint(
                            ui,
                            lang.pick("Тёплый", "Warm"),
                            is_warm,
                            lang.pick(
                                "Мягкий тёплый баланс (R 100% · G 72% · B 52%)",
                                "Cozy warm cinema white balance (R 100% · G 72% · B 52%)",
                            ),
                        ) {
                            ambi.wb_r = 1.0;
                            ambi.wb_g = 0.72;
                            ambi.wb_b = 0.52;
                            ambi_changed = true;
                            wb_changed = true;
                        }
                        if pill_option_hint(
                            ui,
                            "5050 LED",
                            is_5050,
                            lang.pick(
                                "Компенсация зелёного/синего перекоса типичных 5050 RGB лент (R 100% · G 78% · B 65%)",
                                "Compensates typical 5050 RGB strip green/blue bias (R 100% · G 78% · B 65%)",
                            ),
                        ) {
                            ambi.wb_r = 1.0;
                            ambi.wb_g = 0.78;
                            ambi.wb_b = 0.65;
                            ambi_changed = true;
                            wb_changed = true;
                        }
                        if pill_option(ui, "1:1", is_flat) {
                            ambi.wb_r = 1.0;
                            ambi.wb_g = 1.0;
                            ambi.wb_b = 1.0;
                            ambi_changed = true;
                            wb_changed = true;
                        }
                    });
                });

                ui.add_space(6.0);
                let wb_gap = 18.0_f32;
                let wb_col_w = ((ui.available_width() - wb_gap * 2.0 - 4.0 * ui.spacing().item_spacing.x) / 3.0).max(110.0);
                let channels: [(&str, &mut f32, Color32); 3] = [
                    ("R", &mut ambi.wb_r, Color32::from_rgb(215, 95, 95)),
                    ("G", &mut ambi.wb_g, Color32::from_rgb(95, 195, 120)),
                    ("B", &mut ambi.wb_b, Color32::from_rgb(95, 145, 225)),
                ];
                ui.horizontal_top(|ui| {
                    for (idx, (lbl, val, tint)) in channels.into_iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(wb_gap);
                        }
                        ui.allocate_ui_with_layout(
                            Vec2::new(wb_col_w, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(lbl)
                                            .font(FontId::new(11.0, FontFamily::Monospace))
                                            .color(th.muted),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!("{}%", (*val * 100.0).round() as u32))
                                                .font(FontId::new(11.0, FontFamily::Monospace))
                                                .color(th.text),
                                        );
                                    });
                                });
                                let mut f = ((*val - 0.30) / 0.70).clamp(0.0, 1.0);
                                let w = ui.available_width();
                                let (ch, _) = monochrome_slider(
                                    ui,
                                    &mut f,
                                    w,
                                    Some((th.elevated, tint)),
                                );
                                if ch {
                                    *val = (0.30 + f * 0.70).clamp(0.30, 1.0);
                                    ambi_changed = true;
                                    wb_changed = true;
                                }
                            },
                        );
                    }
                });

                if ambi_changed {
                    if let Ok(mut s) = self.shared.settings.lock() {
                        s.ambilight = ambi;
                        s.save();
                    }
                    if wb_changed {
                        let _ = self.cmd_tx.send(LedCmd::RefreshColor);
                    }
                }
            });

            ui.add_space(12.0);

            // === WASAPI LOOPBACK FFT MUSIC SYNC CARD ===
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    // Live 4-bar monochrome spectrum indicator
                    draw_mono_audio_bars(ui, &snap.audio, music_on);

                    ui.add_space(8.0);
                    let hdr_w = (ui.available_width() - 120.0).max(180.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(hdr_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(lang.pick(
                                        "ЦВЕТОМУЗЫКА · WASAPI LOOPBACK FFT",
                                        "MUSIC SYNC · WASAPI LOOPBACK FFT",
                                    ))
                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                    .color(th.text)
                                    .strong(),
                                );
                                mini_tag(ui, "Ctrl+Alt+B");
                                if music_on && !snap.audio_device_name.is_empty() {
                                    mini_tag(ui, if snap.audio.is_fft { "FFT" } else { "PEAK" });
                                }
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(lang.pick(
                                        "Захват системного звука без микрофона с автоподстройкой громкости (AGC) и переподхватом вывода",
                                        "System audio loopback (no mic) with 1024-pt FFT, auto-gain (AGC) & auto device tracking",
                                    ))
                                    .font(FontId::new(11.5, FontFamily::Proportional))
                                    .color(th.muted),
                                )
                                .wrap(),
                            );
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let txt = if music_on {
                            lang.pick("Остановить", "Stop")
                        } else {
                            lang.pick("Запустить", "Start")
                        };
                        if primary_toggle_btn(ui, txt, music_on) {
                            let _ = self.cmd_tx.send(LedCmd::ToggleMode(LedMode::Music));
                        }
                    });
                });

                ui.add_space(10.0);

                let mut mcfg = settings.music.clone();
                let mut m_changed = false;

                // Styles + AGC toggle
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(lang.pick("Стиль:", "Style:"))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(th.muted),
                    );
                    for st_opt in MusicStyle::ALL {
                        if pill_option(ui, st_opt.title(lang), mcfg.style == st_opt) {
                            mcfg.style = st_opt;
                            m_changed = true;
                        }
                    }
                    ui.add_space(10.0);
                    if pill_option(
                        ui,
                        lang.pick("Авто-усиление (AGC)", "Auto-Gain (AGC)"),
                        mcfg.auto_gain,
                    ) {
                        mcfg.auto_gain = !mcfg.auto_gain;
                        m_changed = true;
                    }
                });

                ui.add_space(10.0);

                let m_col_gap = 20.0_f32;
                let m_col_w = ((ui.available_width() - m_col_gap - 2.0 * ui.spacing().item_spacing.x) * 0.5).max(160.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(m_col_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            let mut fps_f = (mcfg.fps as f32 - 4.0) / 20.0;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Частота (FPS)", "Refresh Rate (FPS)"),
                                &format!("{} Hz", mcfg.fps),
                                &mut fps_f,
                            ) {
                                mcfg.fps = (4.0 + fps_f * 20.0).round().clamp(4.0, 24.0) as u8;
                                m_changed = true;
                            }
                            ui.add_space(6.0);

                            let mut sens_f = (mcfg.sensitivity - 0.4) / 2.6;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Чувствительность", "Sensitivity"),
                                &format!("{:.2}x", mcfg.sensitivity),
                                &mut sens_f,
                            ) {
                                mcfg.sensitivity = (0.4 + sens_f * 2.6).clamp(0.4, 3.0);
                                m_changed = true;
                            }
                            ui.add_space(6.0);

                            let mut atk_f = (mcfg.attack - 0.35) / 0.63;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Атака (резкость удара)", "Beat Attack"),
                                &format!("{}%", (mcfg.attack * 100.0).round() as u32),
                                &mut atk_f,
                            ) {
                                mcfg.attack = (0.35 + atk_f * 0.63).clamp(0.35, 0.98);
                                m_changed = true;
                            }
                        },
                    );

                    ui.add_space(m_col_gap);

                    ui.allocate_ui_with_layout(
                        Vec2::new(m_col_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            let mut rel_f = (mcfg.release - 0.10) / 0.75;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Плавность спада", "Decay Smoothing"),
                                &format!("{}%", (mcfg.release * 100.0).round() as u32),
                                &mut rel_f,
                            ) {
                                mcfg.release = (0.10 + rel_f * 0.75).clamp(0.10, 0.85);
                                m_changed = true;
                            }
                            ui.add_space(6.0);

                            let mut min_f = mcfg.min_brightness as f32 / 45.0;
                            if labeled_mono_slider(
                                ui,
                                lang.pick("Фон в тишине", "Silence Floor"),
                                &format!("{}%", mcfg.min_brightness),
                                &mut min_f,
                            ) {
                                mcfg.min_brightness = (min_f * 45.0).round().clamp(0.0, 45.0) as u8;
                                m_changed = true;
                            }
                        },
                    );
                });

                if m_changed {
                    if let Ok(mut s) = self.shared.settings.lock() {
                        s.music = mcfg;
                        s.save();
                    }
                }
            });
        });
    }

    // =========================================================================
    // TAB 4: DEVICES (Saved Strips + Safe Read-Only BLE Scanner)
    // =========================================================================

    fn render_devices_tab(&mut self, ui: &mut egui::Ui, snap: &BleSnapshot, settings: &LedSettings) {
        let th = self.theme.tokens;
        let lang = settings.lang;

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // Saved Devices Card
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    let left_w = (ui.available_width() - 285.0).max(180.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new(lang.pick("СОХРАНЁННЫЕ ЛЕНТЫ", "SAVED STRIPS"))
                                    .font(FontId::new(10.5, FontFamily::Monospace))
                                    .color(th.muted),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(lang.pick(
                                        "Подключается только к включённым здесь устройствам — чужие ленты не трогает",
                                        "Only connects to enabled strips here — ignores other strips nearby",
                                    ))
                                    .font(FontId::new(11.5, FontFamily::Proportional))
                                    .color(th.muted),
                                )
                                .wrap(),
                            );
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let scan_lbl = if snap.scanning {
                            lang.pick("Сканирую…", "Scanning…")
                        } else {
                            lang.pick("Сканировать BLE", "Scan Bluetooth")
                        };
                        if primary_pill_btn(ui, scan_lbl, !snap.scanning) {
                            let _ = self.cmd_tx.send(LedCmd::ScanBle);
                        }
                        if ghost_btn(ui, lang.pick("Откл.", "Disconnect"), snap.connected) {
                            let _ = self.cmd_tx.send(LedCmd::DisconnectAll);
                        }
                        if ghost_btn(
                            ui,
                            lang.pick("Подкл.", "Connect"),
                            !settings.devices.is_empty(),
                        ) {
                            let _ = self.cmd_tx.send(LedCmd::ConnectAll);
                        }
                    });
                });

                ui.add_space(10.0);

                if snap.devices.is_empty() {
                    ui.label(
                        RichText::new(lang.pick(
                            "Список пуст. Нажми «Сканировать BLE» (убедись, что лента не занята телефоном).",
                            "No saved strips yet. Click Scan Bluetooth (make sure the strip is disconnected from your phone app).",
                        ))
                        .font(FontId::new(12.0, FontFamily::Proportional))
                        .color(th.muted),
                    );
                } else {
                    let mut reload = false;
                    let mut delete_addr: Option<String> = None;

                    for dev in &snap.devices {
                        Frame::none()
                            .fill(th.elevated)
                            .stroke(Stroke::new(
                                1.0_f32,
                                if dev.connected {
                                    th.border_strong
                                } else {
                                    th.border
                                },
                            ))
                            .rounding(Rounding::same(th.radius_control))
                            .inner_margin(Margin::symmetric(12.0, 9.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let (dr, _) =
                                        ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                    ui.painter().circle_filled(
                                        dr.center(),
                                        3.5,
                                        if dev.connected {
                                            th.ok
                                        } else if dev.connecting {
                                            th.warn
                                        } else {
                                            th.muted
                                        },
                                    );

                                    ui.vertical(|ui| {
                                        if self.renaming_addr.as_deref() == Some(dev.address.as_str()) {
                                            ui.horizontal(|ui| {
                                                let resp = ui.add(
                                                    egui::TextEdit::singleline(&mut self.rename_buf)
                                                        .desired_width(140.0),
                                                );
                                                if ghost_btn(ui, "OK", true)
                                                    || (resp.lost_focus()
                                                        && ui.input(|i| i.key_pressed(Key::Enter)))
                                                {
                                                    let next_name = self.rename_buf.trim().to_string();
                                                    if !next_name.is_empty() {
                                                        if let Ok(mut s) = self.shared.settings.lock() {
                                                            if let Some(item) = s
                                                                .devices
                                                                .iter_mut()
                                                                .find(|x| x.address.eq_ignore_ascii_case(&dev.address))
                                                            {
                                                                item.name = next_name;
                                                            }
                                                            s.save();
                                                        }
                                                        reload = true;
                                                    }
                                                    self.renaming_addr = None;
                                                }
                                            });
                                        } else {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(&dev.name)
                                                        .font(FontId::new(13.0, FontFamily::Proportional))
                                                        .color(th.text)
                                                        .strong(),
                                                );
                                                let st_tag = if dev.connected {
                                                    lang.pick("CONNECTED", "CONNECTED")
                                                } else if dev.connecting {
                                                    "..."
                                                } else {
                                                    "OFFLINE"
                                                };
                                                mini_tag(ui, st_tag);
                                            });
                                        }

                                        ui.label(
                                            RichText::new(format!(
                                                "{}  {}",
                                                dev.address,
                                                if dev.ble_name.is_empty() {
                                                    ""
                                                } else {
                                                    &dev.ble_name
                                                }
                                            ))
                                            .font(FontId::new(11.0, FontFamily::Monospace))
                                            .color(th.muted),
                                        );
                                        if !dev.connected
                                            && !dev.connecting
                                            && !dev.last_error.is_empty()
                                        {
                                            let err_txt = localize_ble_error(&dev.last_error, lang);
                                            ui.label(
                                                RichText::new(err_txt)
                                                    .font(FontId::new(10.5, FontFamily::Proportional))
                                                    .color(th.danger),
                                            );
                                        }
                                    });

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ghost_btn(ui, "×", true) {
                                            delete_addr = Some(dev.address.clone());
                                        }

                                        if pill_option(
                                            ui,
                                            if dev.enabled { "ON" } else { "OFF" },
                                            dev.enabled,
                                        ) {
                                            if let Ok(mut s) = self.shared.settings.lock() {
                                                if let Some(item) = s
                                                    .devices
                                                    .iter_mut()
                                                    .find(|x| x.address.eq_ignore_ascii_case(&dev.address))
                                                {
                                                    item.enabled = !item.enabled;
                                                }
                                                s.save();
                                            }
                                            reload = true;
                                        }

                                        if ghost_btn(ui, lang.pick("Имя", "Rename"), true) {
                                            self.renaming_addr = Some(dev.address.clone());
                                            self.rename_buf = dev.name.clone();
                                        }

                                        if ghost_btn(ui, lang.pick("Мигнуть", "Blink"), true) {
                                            let _ = self
                                                .cmd_tx
                                                .send(LedCmd::IdentifyDevice(dev.address.clone()));
                                        }

                                        // Cycle RGB channel order (RGB/RBG/GRB/GBR/BRG/BGR)
                                        if ghost_btn(ui, dev.rgb_order.as_str(), true) {
                                            let cur_idx = ChannelOrder::ALL
                                                .iter()
                                                .position(|o| *o == dev.rgb_order)
                                                .unwrap_or(0);
                                            let next_ord =
                                                ChannelOrder::ALL[(cur_idx + 1) % ChannelOrder::ALL.len()];
                                            if let Ok(mut s) = self.shared.settings.lock() {
                                                if let Some(item) = s
                                                    .devices
                                                    .iter_mut()
                                                    .find(|x| x.address.eq_ignore_ascii_case(&dev.address))
                                                {
                                                    item.rgb_order = next_ord;
                                                }
                                                s.save();
                                            }
                                            self.show_toast(format!(
                                                "{}: {}",
                                                lang.pick("Порядок каналов", "Channel order"),
                                                next_ord.as_str()
                                            ));
                                            reload = true;
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }

                    if let Some(addr) = delete_addr {
                        if let Ok(mut s) = self.shared.settings.lock() {
                            s.devices.retain(|d| !d.address.eq_ignore_ascii_case(&addr));
                            s.save();
                        }
                        reload = true;
                    }
                    if reload {
                        let _ = self.cmd_tx.send(LedCmd::ReloadDevices);
                    }
                }
            });

            // Scanned Nearby Devices Card
            if snap.scanning || !snap.scanned.is_empty() {
                ui.add_space(12.0);
                mono_card(ui, |ui| {
                    ui.label(
                        RichText::new(lang.pick(
                            "НАЙДЕННЫЕ УСТРОЙСТВА ПОБЛИЗОСТИ",
                            "NEARBY BLUETOOTH LE DEVICES",
                        ))
                        .font(FontId::new(10.5, FontFamily::Monospace))
                        .color(th.muted),
                    );
                    ui.label(
                        RichText::new(lang.pick(
                            "Сканирование только читает эфир — команды не отправляются без нажатия «Мигнуть»",
                            "Read-only discovery — nothing is sent until you explicitly click Blink or Add",
                        ))
                        .font(FontId::new(11.5, FontFamily::Proportional))
                        .color(th.muted),
                    );
                    ui.add_space(8.0);

                    if snap.scanning {
                        ui.label(
                            RichText::new(lang.pick(
                                "Идёт 5-секундное сканирование Bluetooth LE…",
                                "Scanning nearby Bluetooth LE devices (5s)…",
                            ))
                            .font(FontId::new(12.0, FontFamily::Monospace))
                            .color(th.muted),
                        );
                    } else {
                        let saved_addrs: Vec<String> = settings
                            .devices
                            .iter()
                            .map(|d| d.address.to_uppercase())
                            .collect();

                        for d in &snap.scanned {
                            let already = saved_addrs.iter().any(|a| a == &d.address);
                            Frame::none()
                                .fill(th.elevated)
                                .stroke(Stroke::new(1.0_f32, th.border))
                                .rounding(Rounding::same(th.radius_control))
                                .inner_margin(Margin::symmetric(12.0, 8.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(&d.name)
                                                        .font(FontId::new(12.5, FontFamily::Proportional))
                                                        .color(th.text)
                                                        .strong(),
                                                );
                                                if d.is_lotus {
                                                    mini_tag(ui, "LOTUS / ELK");
                                                }
                                                mini_tag(ui, &format!("{} dBm", d.rssi));
                                            });
                                            ui.label(
                                                RichText::new(&d.address)
                                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                                    .color(th.muted),
                                            );
                                        });

                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            let add_txt = if already {
                                                lang.pick("Добавлена", "Added")
                                            } else {
                                                lang.pick("+ Добавить", "+ Add")
                                            };
                                            if primary_pill_btn(ui, add_txt, !already) {
                                                if let Ok(mut s) = self.shared.settings.lock() {
                                                    s.devices.push(SavedDevice {
                                                        address: d.address.clone(),
                                                        name: d.name.clone(),
                                                        ble_name: d.name.clone(),
                                                        rgb_order: ChannelOrder::RGB,
                                                        enabled: true,
                                                    });
                                                    s.save();
                                                }
                                                let _ = self.cmd_tx.send(LedCmd::ReloadDevices);
                                                self.show_toast(format!(
                                                    "{}: {}",
                                                    lang.pick("Добавлена", "Added"),
                                                    d.name
                                                ));
                                            }
                                            if d.is_lotus && ghost_btn(ui, lang.pick("Мигнуть", "Blink"), true) {
                                                let _ = self
                                                    .cmd_tx
                                                    .send(LedCmd::IdentifyDevice(d.address.clone()));
                                            }
                                        });
                                    });
                                });
                            ui.add_space(5.0);
                        }
                    }
                });
            }
        });
    }

    // =========================================================================
    // TAB 5: SETTINGS (Sleep Timer, Language, Autostart, Hotkeys, Data)
    // =========================================================================

    fn render_settings_tab(&mut self, ui: &mut egui::Ui, snap: &BleSnapshot, settings: &LedSettings) {
        let th = self.theme.tokens;
        let lang = settings.lang;

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // Sleep Timer Card
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(lang.pick("ТАЙМЕР ВЫКЛЮЧЕНИЯ", "SLEEP TIMER"))
                                .font(FontId::new(10.5, FontFamily::Monospace))
                                .color(th.muted),
                        );
                        ui.label(
                            RichText::new(lang.pick(
                                "Автоматически погасит подсветку через заданное время",
                                "Automatically turns off all connected strips after countdown",
                            ))
                            .font(FontId::new(11.5, FontFamily::Proportional))
                            .color(th.muted),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let t_txt = if snap.sleep_remaining_secs > 0 {
                            format_timer_short(snap.sleep_remaining_secs)
                        } else {
                            lang.pick("Выкл", "Off").to_string()
                        };
                        ui.label(
                            RichText::new(t_txt)
                                .font(FontId::new(14.0, FontFamily::Monospace))
                                .color(th.text)
                                .strong(),
                        );
                    });
                });

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    for (mins, lbl) in [
                        (15, lang.pick("15 мин", "15m")),
                        (30, lang.pick("30 мин", "30m")),
                        (60, lang.pick("1 час", "1h")),
                        (90, lang.pick("1.5 ч", "1.5h")),
                        (120, lang.pick("2 часа", "2h")),
                        (0, lang.pick("Сброс", "Reset")),
                    ] {
                        if ghost_btn(ui, lbl, true) {
                            let _ = self.cmd_tx.send(LedCmd::SetSleepTimer(mins));
                            self.show_toast(if mins > 0 {
                                format!("{} {}m", lang.pick("Таймер:", "Timer:"), mins)
                            } else {
                                lang.pick("Таймер сброшен", "Timer cleared").to_string()
                            });
                        }
                    }
                });
            });

            ui.add_space(12.0);

            // General & Behavior Card
            mono_card(ui, |ui| {
                ui.label(
                    RichText::new(lang.pick("ОБЩИЕ НАСТРОЙКИ", "GENERAL"))
                        .font(FontId::new(10.5, FontFamily::Monospace))
                        .color(th.muted),
                );
                ui.add_space(8.0);

                // Language switcher
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.pick("Язык интерфейса", "Interface language"))
                            .font(FontId::new(12.5, FontFamily::Proportional))
                            .color(th.text),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        for l in Lang::ALL {
                            if pill_option(ui, l.display_name(), settings.lang == l) {
                                if let Ok(mut s) = self.shared.settings.lock() {
                                    s.lang = l;
                                    s.save();
                                }
                                if let Some(ref tray) = self.tray {
                                    tray.set_lang(l);
                                }
                            }
                        }
                    });
                });

                ui.add_space(6.0);

                // Autostart
                setting_toggle_row(
                    ui,
                    lang.pick("Автозапуск с Windows", "Start with Windows"),
                    lang.pick(
                        "Запуск свёрнутым в трей (--minimized) при старте системы",
                        "Launch minimized to tray (--minimized) on Windows sign-in",
                    ),
                    self.autostart_cached,
                    |next| {
                        if set_autostart(next).is_ok() {
                            self.autostart_cached = next;
                        }
                    },
                );

                let mut s_auto = settings.auto_connect;
                let mut s_blur = settings.auto_hide_on_blur;
                let mut s_quit_off = settings.turn_off_on_quit;
                let mut s_lock_off = settings.auto_power_on_lock_sleep;
                let mut s_hk = settings.hotkeys_enabled;
                let mut s_upd = settings.check_updates;
                let mut changed = false;

                setting_toggle_row(
                    ui,
                    lang.pick("Автоподключение Bluetooth", "Auto-connect Bluetooth"),
                    lang.pick(
                        "Держит постоянное быстрое соединение и восстанавливает связь",
                        "Maintains persistent low-latency BLE connection with auto-reconnect",
                    ),
                    s_auto,
                    |v| {
                        s_auto = v;
                        changed = true;
                    },
                );

                setting_toggle_row(
                    ui,
                    lang.pick("Прятать окно при потере фокуса", "Auto-hide on blur"),
                    lang.pick(
                        "Скрывать окно в трей при клике мимо (если не нажата кнопка pin)",
                        "Hide popup when clicking outside (unless pinned)",
                    ),
                    s_blur,
                    |v| {
                        s_blur = v;
                        changed = true;
                    },
                );

                setting_toggle_row(
                    ui,
                    lang.pick("Глобальные горячие клавиши", "Global hotkeys"),
                    lang.pick(
                        "Работают поверх игр и в свёрнутом состоянии",
                        "Work globally over fullscreen games and while hidden",
                    ),
                    s_hk,
                    |v| {
                        s_hk = v;
                        changed = true;
                    },
                );

                setting_toggle_row(
                    ui,
                    lang.pick(
                        "Автовыключение при блокировке и сне",
                        "Auto-off on lock, sleep & shutdown",
                    ),
                    lang.pick(
                        "Гасит ленту при Win+L, погасании экрана, сне и выключении Windows, и возвращает свет при пробуждении",
                        "Turns off strip on Win+L, display off, sleep, or Windows shutdown and restores it on wake/unlock",
                    ),
                    s_lock_off,
                    |v| {
                        s_lock_off = v;
                        changed = true;
                    },
                );

                setting_toggle_row(
                    ui,
                    lang.pick("Выключать ленту при выходе", "Turn off strip on quit"),
                    lang.pick(
                        "Отправит команду OFF перед закрытием программы",
                        "Sends power OFF command cleanly before exiting",
                    ),
                    s_quit_off,
                    |v| {
                        s_quit_off = v;
                        changed = true;
                    },
                );

                setting_toggle_row(
                    ui,
                    lang.pick("Тихая проверка обновлений", "Silent update check"),
                    lang.pick(
                        "Без всплывающих окон — показывает аккуратный бейдж в шапке при выходе нового релиза",
                        "No popups — shows a subtle top-bar badge when a newer GitHub release is available",
                    ),
                    s_upd,
                    |v| {
                        s_upd = v;
                        changed = true;
                    },
                );

                if changed {
                    let hk_changed = s_hk != settings.hotkeys_enabled;
                    if let Ok(mut s) = self.shared.settings.lock() {
                        s.auto_connect = s_auto;
                        s.auto_hide_on_blur = s_blur;
                        s.turn_off_on_quit = s_quit_off;
                        s.auto_power_on_lock_sleep = s_lock_off;
                        s.hotkeys_enabled = s_hk;
                        s.check_updates = s_upd;
                        s.save();
                    }
                    if hk_changed {
                        reload_hotkeys(&self.shared);
                    }
                }

                // Flat in-app update status & manual check row
                ui.add_space(4.0);
                mono_core::widgets::update_settings_row(ui, &self.updater, lang == Lang::Ru);
            });

            ui.add_space(12.0);

            // Global Hotkeys Card (with master disable + individual per-bind ON/OFF switches)
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.pick("ГОРЯЧИЕ КЛАВИШИ", "GLOBAL HOTKEYS"))
                            .font(FontId::new(10.5, FontFamily::Monospace))
                            .color(th.muted),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let status = if settings.hotkeys_enabled {
                            lang.pick("Активны (можно отключить по одному)", "Active (toggle individually)")
                        } else {
                            lang.pick("Все глобальные бинды сняты с Windows", "All global hotkeys unregistered")
                        };
                        ui.label(
                            RichText::new(status)
                                .font(FontId::new(10.5, FontFamily::Proportional))
                                .color(th.muted),
                        );
                    });
                });
                ui.add_space(8.0);

                let mut hk_flags = settings.hotkeys.clone();
                let mut hk_dirty = false;
                let master_on = settings.hotkeys_enabled;

                let binds: [(&str, &str, &mut bool); 5] = [
                    ("Ctrl+Alt+L", lang.pick("Вкл / Выкл подсветку", "Toggle LED power"), &mut hk_flags.power),
                    ("Ctrl+Alt+Shift+L", lang.pick("Показать / скрыть окно", "Show / hide window"), &mut hk_flags.popup),
                    ("Ctrl+Alt+Up / Down", lang.pick("Яркость ±15%", "Brightness ±15%"), &mut hk_flags.brightness),
                    ("Ctrl+Alt+E", lang.pick("Вкл / Выкл Ambilight", "Toggle Ambilight"), &mut hk_flags.ambilight),
                    ("Ctrl+Alt+B", lang.pick("Вкл / Выкл Цветомузыку", "Toggle Music Sync"), &mut hk_flags.music),
                ];

                for (key_txt, desc, flag) in binds {
                    let active = master_on && *flag;
                    Frame::none()
                        .fill(th.elevated)
                        .stroke(Stroke::new(1.0_f32, th.border))
                        .rounding(Rounding::same(th.radius_control))
                        .inner_margin(Margin::symmetric(10.0, 6.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(key_txt)
                                        .font(FontId::new(11.0, FontFamily::Monospace))
                                        .color(if active { th.text } else { th.muted }),
                                );
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(desc)
                                        .font(FontId::new(11.5, FontFamily::Proportional))
                                        .color(if active { th.text } else { th.muted }),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add_enabled_ui(master_on, |ui| {
                                        if pill_option(ui, if *flag { "ON" } else { "OFF" }, active) {
                                            *flag = !*flag;
                                            hk_dirty = true;
                                        }
                                    });
                                });
                            });
                        });
                    ui.add_space(5.0);
                }

                if hk_dirty {
                    if let Ok(mut s) = self.shared.settings.lock() {
                        s.hotkeys = hk_flags;
                        s.save();
                    }
                    reload_hotkeys(&self.shared);
                }
            });

            ui.add_space(12.0);

            // Footer actions
            mono_card(ui, |ui| {
                ui.horizontal(|ui| {
                    let path_w = (ui.available_width() - 255.0).max(160.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(path_w, 24.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "{} · v{}",
                                        LedSettings::data_dir().display(),
                                        env!("CARGO_PKG_VERSION")
                                    ))
                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                    .color(th.muted),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let quit_ctx = ui.ctx().clone();
                        if ghost_btn(ui, lang.pick("Выйти из mono.led", "Quit mono.led"), true) {
                            self.quit_app(&quit_ctx);
                        }
                        if ghost_btn(ui, lang.pick("Папка настроек", "Data folder"), true) {
                            let dir = LedSettings::data_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            let _ = std::process::Command::new("explorer").arg(dir).spawn();
                        }
                    });
                });
            });
        });
    }

    // =========================================================================
    // CUSTOM COLOR WHEEL WIDGET
    // =========================================================================

    fn render_color_wheel(
        &self,
        ui: &mut egui::Ui,
        size: f32,
        cur_rgb: (u8, u8, u8),
    ) -> Option<(u8, u8, u8, bool)> {
        let th = self.theme.tokens;
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click_and_drag());
        let center = rect.center();
        let radius = size * 0.5;

        if let Some(ref tex) = self.wheel_tex {
            ui.painter().image(
                tex.id(),
                rect,
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }

        // Crisp subtle zinc border ring
        ui.painter()
            .circle_stroke(center, radius - 0.5, Stroke::new(1.0_f32, th.border_strong));

        let (h, s, _) = rgb_to_hsv(cur_rgb.0, cur_rgb.1, cur_rgb.2);
        let angle = h * std::f32::consts::TAU;
        let handle_pos = egui::pos2(
            center.x + angle.cos() * (s * (radius - 2.0)),
            center.y + angle.sin() * (s * (radius - 2.0)),
        );

        ui.painter().circle_filled(
            handle_pos,
            8.0,
            Color32::from_rgb(cur_rgb.0, cur_rgb.1, cur_rgb.2),
        );
        ui.painter()
            .circle_stroke(handle_pos, 9.0, Stroke::new(2.0_f32, th.bg));
        ui.painter()
            .circle_stroke(handle_pos, 7.5, Stroke::new(2.0_f32, th.text));

        let active_drag = resp.dragged() || resp.clicked();
        let released = resp.drag_stopped() || resp.clicked();

        if active_drag || released {
            if let Some(pos) = resp.interact_pointer_pos() {
                let dx = pos.x - center.x;
                let dy = pos.y - center.y;
                let dist = dx.hypot(dy).min(radius);
                let nh = (dy.atan2(dx) / std::f32::consts::TAU).rem_euclid(1.0);
                let ns = (dist / radius).clamp(0.0, 1.0);
                let (r, g, b) = hsv_to_rgb(nh, ns, 1.0);
                return Some((r, g, b, released));
            }
        }
        None
    }
}

impl eframe::App for MonoledApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.theme.tokens.clear_color()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events_and_tray(ctx);

        // Automated screenshot capture mode (used for GitHub README preview)
        if let Some(ref shot_path) = self.screenshot_path.clone() {
            let captured = ctx.input(|i| {
                i.events.iter().find_map(|ev| match ev {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(img) = captured {
                save_color_image_png(&img, shot_path);
                self.quit_app(ctx);
                return;
            }
            if !self.screenshot_requested {
                let connected = self
                    .shared
                    .snapshot
                    .lock()
                    .map(|s| s.connected)
                    .unwrap_or(false);
                let elapsed = self.screenshot_started.elapsed();
                let ready = if self.screenshot_wait_ble {
                    (connected && elapsed >= Duration::from_millis(500))
                        || elapsed >= Duration::from_secs(7)
                } else {
                    elapsed >= Duration::from_millis(350)
                };
                if ready {
                    self.screenshot_requested = true;
                    ctx.send_viewport_cmd(ViewportCommand::Screenshot);
                }
            }
        }

        if self.shutdown_requested.swap(false, Ordering::SeqCst) {
            self.tray = None;
            self.quit_app(ctx);
            return;
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.force_quit {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.set_visible(ctx, false);
        }

        let mut is_vis = self.shared.visible.load(Ordering::Relaxed);
        let is_pinned = self.shared.pinned.load(Ordering::Relaxed);

        // Detect visibility transition triggered from tray/hotkey/single-instance thread:
        // render 1 fresh UI frame while still hidden, then reveal on the very next frame so
        // DWM never flashes a stale/black OpenGL back-buffer.
        if self.startup_stage >= 2 {
            if is_vis && !self.was_visible && !self.hidden_by_fullscreen {
                self.theme.sync_now(ctx, self.hwnd);
                self.was_visible = true;
                self.pending_reveal = true;
                self.shown_at = Instant::now();
                self.dwm_applied = false;
            } else if !is_vis && self.was_visible {
                self.set_visible(ctx, false);
            } else if self.pending_reveal && is_vis {
                self.pending_reveal = false;
                self.reveal_now(ctx);
                self.repaint_burst = 3;
            }
        }

        let mut force_render_frame = false;
        if self.startup_stage == 0 {
            force_render_frame = true;
            self.startup_stage = 1;
            if self.hide_after_first_frame {
                self.was_visible = false;
                self.shared.visible.store(false, Ordering::Relaxed);
                is_vis = false;
            }
            ctx.request_repaint();
        } else if self.startup_stage == 1 {
            self.startup_stage = 2;
            if self.hide_after_first_frame {
                self.hide_after_first_frame = false;
                self.was_visible = false;
                self.shared.visible.store(false, Ordering::Relaxed);
                hide_hwnd(self.hwnd);
                return;
            }
            self.reveal_now(ctx);
            self.was_visible = true;
            self.repaint_burst = 2;
        }

        if self.hidden_by_fullscreen && !force_render_frame {
            return;
        }

        if is_vis && !self.pending_reveal && !self.dwm_applied {
            apply_dwm_style_for_theme(
                self.hwnd,
                self.theme.tokens.is_dark,
                self.theme.tokens.border_colorref(),
            );
            self.dwm_applied = true;
        }

        if is_vis && !self.pending_reveal && self.screenshot_path.is_none() {
            let fg = get_foreground_hwnd();
            if fg == self.hwnd {
                self.ever_had_focus = true;
            }
            let auto_hide = self
                .shared
                .settings
                .lock()
                .map(|s| s.auto_hide_on_blur)
                .unwrap_or(false);
            if auto_hide
                && !is_pinned
                && !self.updater.snapshot().modal_open
                && self.ever_had_focus
                && self.shown_at.elapsed() > Duration::from_millis(380)
                && fg != 0
                && fg != self.hwnd
            {
                self.set_visible_with_reason(ctx, false, true);
                is_vis = false;
            }
        }

        if is_vis && !self.pending_reveal {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                if self.renaming_addr.is_some() {
                    self.renaming_addr = None;
                } else if !self.updater.snapshot().modal_open && !ctx.wants_keyboard_input() {
                    self.set_visible(ctx, false);
                    is_vis = false;
                }
            } else if !ctx.wants_keyboard_input() {
                ctx.input(|i| {
                    if i.modifiers.ctrl {
                        if i.key_pressed(Key::Num1) {
                            self.tab = Tab::Light;
                        } else if i.key_pressed(Key::Num2) {
                            self.tab = Tab::Effects;
                        } else if i.key_pressed(Key::Num3) {
                            self.tab = Tab::Sync;
                        } else if i.key_pressed(Key::Num4) {
                            self.tab = Tab::Devices;
                        } else if i.key_pressed(Key::Num5) {
                            self.tab = Tab::Settings;
                        }
                    }
                });
            }
            handle_frameless_resize(ctx);
        }

        if !is_vis && !force_render_frame {
            return;
        }

        if is_vis {
            self.theme.poll(ctx, self.hwnd);
        }
        let th = self.theme.tokens;

        if let Some((_, t)) = &self.status_toast {
            if t.elapsed() > Duration::from_secs(3) {
                self.status_toast = None;
            }
        }

        let snap = self
            .shared
            .snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let settings = self
            .shared
            .settings
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        self.render_top_bar(ctx, &snap, &settings);

        egui::CentralPanel::default()
            .frame(
                Frame::none()
                    .fill(th.bg)
                    .inner_margin(Margin::symmetric(16.0, 12.0)),
            )
            .show(ctx, |ui| {
                match self.tab {
                    Tab::Light => self.render_light_tab(ui, &snap, &settings),
                    Tab::Effects => self.render_effects_tab(ui, &settings),
                    Tab::Sync => self.render_sync_tab(ui, &snap, &settings),
                    Tab::Devices => self.render_devices_tab(ui, &snap, &settings),
                    Tab::Settings => self.render_settings_tab(ui, &snap, &settings),
                }

                if let Some((ref msg, _)) = self.status_toast {
                    mono_core::widgets::toast_overlay(ctx, "monoled_toast", msg);
                }
            });

        let mut restart_for_update = false;
        mono_core::widgets::update_modal_overlay(
            ctx,
            &self.updater,
            "mono.led",
            settings.lang == Lang::Ru,
            || {
                restart_for_update = true;
            },
        );
        if restart_for_update {
            self.quit_app(ctx);
            return;
        }

        // Request next frame cleanly without repainting while hidden.
        // Note: while pending_reveal is true, the Win32 window is still SW_HIDE, so
        // winit's request_redraw() alone is dropped by Windows — wake_hidden_hwnd posts
        // an explicit WM_PAINT so Frame N+1 is guaranteed to run and reveal the freshly painted UI.
        if self.pending_reveal {
            ctx.request_repaint();
            wake_hidden_hwnd(self.hwnd);
        } else if self.startup_stage < 2 {
            ctx.request_repaint();
        } else if self.repaint_burst > 0 {
            self.repaint_burst -= 1;
            ctx.request_repaint();
        } else if is_vis && self.shared.visible.load(Ordering::Relaxed) {
            let live = settings.state.power
                && matches!(
                    settings.state.mode,
                    LedMode::Ambilight | LedMode::Music | LedMode::SwEffect
                );
            let delay_ms = if live || snap.scanning {
                45
            } else if self.status_toast.is_some() || snap.sleep_remaining_secs > 0 {
                400
            } else {
                1000
            };
            ctx.request_repaint_after(Duration::from_millis(delay_ms));
        }
    }
}

// =============================================================================
// REUSABLE MONOCHROME WIDGETS & HELPERS
// =============================================================================

fn mono_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let th = active_tokens(ui.ctx());
    Frame::none()
        .fill(th.surface)
        .stroke(Stroke::new(1.0_f32, th.border))
        .rounding(Rounding::same(th.radius_card))
        .inner_margin(Margin::symmetric(14.0, 12.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn mini_tag(ui: &mut egui::Ui, text: &str) {
    let th = active_tokens(ui.ctx());
    Frame::none()
        .fill(th.elevated)
        .stroke(Stroke::new(1.0_f32, th.border))
        .rounding(Rounding::same(th.radius_kbd))
        .inner_margin(Margin::symmetric(5.0, 1.0))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::new(9.5, FontFamily::Monospace))
                    .color(th.muted),
            );
        });
}

fn primary_pill_btn(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let th = active_tokens(ui.ctx());
    let btn = egui::Button::new(
        RichText::new(text)
            .font(FontId::new(11.5, FontFamily::Proportional))
            .color(if enabled { th.accent_fg } else { th.muted })
            .strong(),
    )
    .fill(if enabled { th.accent } else { th.elevated })
    .stroke(Stroke::new(1.0_f32, if enabled { th.accent } else { th.border }))
    .rounding(Rounding::same(th.radius_control))
    .min_size(Vec2::new(0.0, 26.0));
    ui.add_enabled(enabled, btn).clicked()
}

fn primary_toggle_btn(ui: &mut egui::Ui, text: &str, active: bool) -> bool {
    let th = active_tokens(ui.ctx());
    let btn = egui::Button::new(
        RichText::new(text)
            .font(FontId::new(12.0, FontFamily::Proportional))
            .color(if active { th.accent_fg } else { th.text })
            .strong(),
    )
    .fill(if active { th.accent } else { th.elevated })
    .stroke(Stroke::new(1.0_f32, if active { th.accent } else { th.border_strong }))
    .rounding(Rounding::same(th.radius_control))
    .min_size(Vec2::new(96.0, 28.0));
    ui.add(btn).clicked()
}

fn ghost_btn(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let th = active_tokens(ui.ctx());
    let btn = egui::Button::new(
        RichText::new(text)
            .font(FontId::new(11.5, FontFamily::Proportional))
            .color(if enabled { th.text } else { th.muted }),
    )
    .fill(th.elevated)
    .stroke(Stroke::new(1.0_f32, th.border))
    .rounding(Rounding::same(th.radius_control))
    .min_size(Vec2::new(0.0, 25.0));
    ui.add_enabled(enabled, btn).clicked()
}

fn pill_option(ui: &mut egui::Ui, text: &str, active: bool) -> bool {
    let th = active_tokens(ui.ctx());
    let btn = egui::Button::new(
        RichText::new(text)
            .font(FontId::new(11.0, FontFamily::Proportional))
            .color(if active { th.accent_fg } else { th.muted }),
    )
    .fill(if active { th.accent } else { th.elevated })
    .stroke(Stroke::new(1.0_f32, if active { th.accent } else { th.border }))
    .rounding(Rounding::same(th.radius_control))
    .min_size(Vec2::new(0.0, 23.0));
    ui.add(btn).clicked()
}

fn pill_option_hint(ui: &mut egui::Ui, text: &str, active: bool, hint: &str) -> bool {
    let th = active_tokens(ui.ctx());
    let btn = egui::Button::new(
        RichText::new(text)
            .font(FontId::new(11.0, FontFamily::Proportional))
            .color(if active { th.accent_fg } else { th.muted }),
    )
    .fill(if active { th.accent } else { th.elevated })
    .stroke(Stroke::new(1.0_f32, if active { th.accent } else { th.border }))
    .rounding(Rounding::same(th.radius_control))
    .min_size(Vec2::new(0.0, 23.0));
    ui.add(btn).on_hover_text(hint).clicked()
}

fn setting_toggle_row(
    ui: &mut egui::Ui,
    title: &str,
    desc: &str,
    value: bool,
    on_toggle: impl FnOnce(bool),
) {
    let th = active_tokens(ui.ctx());
    ui.horizontal(|ui| {
        let text_w = (ui.available_width() - 64.0).max(180.0);
        ui.allocate_ui_with_layout(
            Vec2::new(text_w, 0.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.label(
                    RichText::new(title)
                        .font(FontId::new(12.5, FontFamily::Proportional))
                        .color(th.text),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(desc)
                            .font(FontId::new(11.0, FontFamily::Proportional))
                            .color(th.muted),
                    )
                    .wrap(),
                );
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if pill_option(ui, if value { "ON" } else { "OFF" }, value) {
                on_toggle(!value);
            }
        });
    });
    ui.add_space(6.0);
}

fn labeled_mono_slider(
    ui: &mut egui::Ui,
    label: &str,
    value_text: &str,
    value_01: &mut f32,
) -> bool {
    let th = active_tokens(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(label)
                .font(FontId::new(11.5, FontFamily::Proportional))
                .color(th.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(value_text)
                    .font(FontId::new(11.5, FontFamily::Monospace))
                    .color(th.text),
            );
        });
    });
    let w = ui.available_width();
    let (ch, _) = monochrome_slider(ui, value_01, w, None);
    ch
}

/// Exact monomix-style custom monochrome slider with optional subtle tint endpoints.
fn monochrome_slider(
    ui: &mut egui::Ui,
    value: &mut f32,
    width: f32,
    tint_ends: Option<(Color32, Color32)>,
) -> (bool, bool) {
    let th = active_tokens(ui.ctx());
    let height = 20.0;
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(width.max(60.0), height), Sense::click_and_drag());

    let mut changed = false;
    if resp.dragged() || resp.clicked() || resp.drag_stopped() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let pad = 6.0;
            let usable = (rect.width() - pad * 2.0).max(1.0);
            let next = ((pos.x - (rect.left() + pad)) / usable).clamp(0.0, 1.0);
            if (next - *value).abs() > 0.002 {
                *value = next;
                changed = true;
            }
        }
    }
    let released = resp.drag_stopped() || resp.clicked();

    let track_h = 5.0;
    let pad = 6.0;
    let track_rect = Rect::from_min_max(
        egui::pos2(rect.left() + pad, rect.center().y - track_h * 0.5),
        egui::pos2(rect.right() - pad, rect.center().y + track_h * 0.5),
    );
    ui.painter()
        .rect_filled(track_rect, Rounding::same(2.5), th.elevated);

    if let Some((left_c, right_c)) = tint_ends {
        // Subtle 12-segment warm-to-cool kelvin preview inside track
        let segs = 12;
        let seg_w = track_rect.width() / segs as f32;
        for i in 0..segs {
            let t = i as f32 / (segs - 1) as f32;
            let c = Color32::from_rgb(
                (left_c.r() as f32 * (1.0 - t) + right_c.r() as f32 * t) as u8,
                (left_c.g() as f32 * (1.0 - t) + right_c.g() as f32 * t) as u8,
                (left_c.b() as f32 * (1.0 - t) + right_c.b() as f32 * t) as u8,
            );
            let sr = Rect::from_min_size(
                egui::pos2(track_rect.left() + seg_w * i as f32, track_rect.top() + 1.0),
                Vec2::new(seg_w + 0.5, 3.0),
            );
            ui.painter().rect_filled(sr, Rounding::same(1.5), c);
        }
    } else {
        let frac = value.clamp(0.0, 1.0);
        let fill_rect = Rect::from_min_size(
            egui::pos2(track_rect.left(), track_rect.center().y - 1.5),
            Vec2::new(track_rect.width() * frac, 3.0),
        );
        ui.painter()
            .rect_filled(fill_rect, Rounding::same(1.5), th.accent);
    }

    let frac = value.clamp(0.0, 1.0);
    let thumb_x = track_rect.left() + track_rect.width() * frac;
    let thumb_r = if resp.hovered() || resp.dragged() {
        6.2
    } else {
        5.2
    };
    ui.painter()
        .circle_filled(egui::pos2(thumb_x, track_rect.center().y), thumb_r, th.text);

    (changed, released)
}

fn draw_mono_audio_bars(ui: &mut egui::Ui, audio: &crate::model::AudioMetrics, active: bool) {
    let th = active_tokens(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(66.0, 34.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, Rounding::same(th.radius_control), th.elevated);
    ui.painter()
        .rect_stroke(rect, Rounding::same(th.radius_control), Stroke::new(1.0_f32, th.border));

    let vals = if active {
        [audio.level, audio.bass, audio.mid, audio.treble]
    } else {
        [0.12, 0.12, 0.12, 0.12]
    };

    let inner = rect.shrink(6.0);
    let gap = 4.0;
    let bar_w = (inner.width() - gap * 3.0) / 4.0;
    for (i, v) in vals.iter().enumerate() {
        let bx = inner.left() + i as f32 * (bar_w + gap);
        let track = Rect::from_min_size(egui::pos2(bx, inner.top()), Vec2::new(bar_w, inner.height()));
        ui.painter().rect_filled(track, Rounding::same(2.0), th.elevated);

        let fh = (inner.height() * v.clamp(0.08, 1.0)).max(3.0);
        let fill = Rect::from_min_size(
            egui::pos2(bx, inner.bottom() - fh),
            Vec2::new(bar_w, fh),
        );
        ui.painter().rect_filled(
            fill,
            Rounding::same(2.0),
            if active { th.text } else { th.muted },
        );
    }
}

fn build_color_wheel_texture(ctx: &egui::Context, px: usize) -> TextureHandle {
    let r = px as f32 * 0.5;
    let mut pixels = vec![Color32::TRANSPARENT; px * px];
    for y in 0..px {
        for x in 0..px {
            let dx = x as f32 - r + 0.5;
            let dy = y as f32 - r + 0.5;
            let dist = dx.hypot(dy);
            if dist <= r {
                let h = (dy.atan2(dx) / std::f32::consts::TAU).rem_euclid(1.0);
                let s = (dist / r).clamp(0.0, 1.0);
                let (cr, cg, cb) = hsv_to_rgb(h, s, 1.0);
                let alpha = ((r - dist) / 1.8).clamp(0.0, 1.0);
                pixels[y * px + x] =
                    Color32::from_rgba_unmultiplied(cr, cg, cb, (alpha * 255.0) as u8);
            }
        }
    }
    let img = ColorImage {
        size: [px, px],
        pixels,
    };
    ctx.load_texture("monoled_color_wheel", img, TextureOptions::LINEAR)
}

fn parse_hex_color(s: &str) -> Option<(u8, u8, u8)> {
    let clean = s.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(clean, 16).ok()?;
    Some((((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8))
}

fn localize_ble_error(err: &str, lang: Lang) -> String {
    if err.contains("busy with phone") || err.contains("unreachable") {
        lang.pick(
            "Нет ответа — проверь питание или закрой Lotus Lantern на телефоне",
            "Device unreachable — check power or close Lotus Lantern on your phone",
        )
        .to_string()
    } else if err.contains("0xFFF0") || err.contains("0xFFF3") {
        lang.pick(
            "Неподдерживаемый BLE-контроллер (нет сервиса 0xFFF0 / 0xFFF3)",
            "Unsupported BLE controller (missing GATT 0xFFF0 / 0xFFF3)",
        )
        .to_string()
    } else if err.contains("GATT write failed") {
        lang.pick("Потеряна связь с лентой — переподключение…", "BLE link dropped — reconnecting…")
            .to_string()
    } else {
        err.to_string()
    }
}

fn format_timer_short(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}", m, s)
    }
}

fn save_color_image_png(img: &ColorImage, path: &str) {
    // Minimal uncompressed/stored PNG encoder (zero external image crate needed!)
    let w = img.size[0] as u32;
    let h = img.size[1] as u32;
    let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0); // filter type None
        for x in 0..w as usize {
            let c = img.pixels[y * w as usize + x];
            raw.push(c.r());
            raw.push(c.g());
            raw.push(c.b());
            raw.push(c.a());
        }
    }
    let png = encode_uncompressed_png(w, h, &raw);
    let _ = std::fs::write(path, png);
}

fn encode_uncompressed_png(w: u32, h: u32, scanlines: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn adler32(data: &[u8]) -> u32 {
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &byte in data {
            a = (a + byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    fn write_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let mut out = Vec::new();
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    write_chunk(&mut out, b"IHDR", &ihdr);

    // Zlib stored blocks (no compression, universally valid)
    let mut zlib = Vec::new();
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < scanlines.len() {
        let chunk_len = (scanlines.len() - offset).min(65535);
        let is_last = offset + chunk_len >= scanlines.len();
        zlib.push(if is_last { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&scanlines[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(scanlines).to_be_bytes());
    write_chunk(&mut out, b"IDAT", &zlib);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

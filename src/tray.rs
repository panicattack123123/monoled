use eframe::egui;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::engine::{LedCmd, LedShared, UiEvent};
use crate::i18n::Lang;
use crate::model::LedMode;
use crate::win_api::{
    get_foreground_hwnd, get_system_dpi, hide_hwnd, is_window_visible, wake_hidden_hwnd,
};

pub enum TrayAction {
    OpenDataFolder,
    Quit,
}

pub struct AppTray {
    tray: TrayIcon,
    rx: Receiver<TrayAction>,
    item_open: MenuItem,
    item_power: MenuItem,
    item_ambi: MenuItem,
    item_music: MenuItem,
    item_reconn: MenuItem,
    item_folder: MenuItem,
    item_quit: MenuItem,
}

impl AppTray {
    pub fn new(
        ctx: egui::Context,
        shared: Arc<LedShared>,
        cmd_tx: Sender<LedCmd>,
        hwnd: isize,
        lang: Lang,
    ) -> Result<Self, String> {
        let menu = Menu::new();
        let item_open = MenuItem::new(lang.pick("Открыть mono.led", "Open mono.led"), true, None);
        let item_power = MenuItem::new(lang.pick("Вкл / выкл ленту", "Toggle LED power"), true, None);
        let item_ambi = MenuItem::new(lang.pick("Ambilight (экран)", "Ambilight (screen)"), true, None);
        let item_music = MenuItem::new(lang.pick("Цветомузыка (звук)", "Music sync (audio)"), true, None);
        let item_reconn = MenuItem::new(lang.pick("Переподключить BLE", "Reconnect BLE"), true, None);
        let item_folder = MenuItem::new(lang.pick("Папка настроек", "Settings folder"), true, None);
        let item_quit = MenuItem::new(lang.pick("Выход", "Quit"), true, None);

        let id_open = item_open.id().clone();
        let id_power = item_power.id().clone();
        let id_ambi = item_ambi.id().clone();
        let id_music = item_music.id().clone();
        let id_reconn = item_reconn.id().clone();
        let id_folder = item_folder.id().clone();
        let id_quit = item_quit.id().clone();

        let _ = menu.append(&item_open);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_power);
        let _ = menu.append(&item_ambi);
        let _ = menu.append(&item_music);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_reconn);
        let _ = menu.append(&item_folder);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        let (rgba, dim) = if get_system_dpi() <= 96 {
            (include_bytes!("../assets/icon_16.rgba").to_vec(), 16u32)
        } else {
            (include_bytes!("../assets/icon_32.rgba").to_vec(), 32u32)
        };
        let icon = Icon::from_rgba(rgba, dim, dim).map_err(|e| e.to_string())?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(lang.pick("mono.led — управление LED-лентой", "mono.led — BLE LED controller"))
            .with_icon(icon)
            .build()
            .map_err(|e| e.to_string())?;

        let (tx, rx) = mpsc::channel::<TrayAction>();

        let ctx_icon = ctx.clone();
        let sh_icon = shared.clone();
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let fg = get_foreground_hwnd();
                let open_and_focused = is_window_visible(hwnd) && fg == hwnd;
                if open_and_focused {
                    sh_icon.visible.store(false, Ordering::Relaxed);
                    hide_hwnd(hwnd);
                } else {
                    sh_icon.push_event(UiEvent::ShowPopup);
                    sh_icon.visible.store(true, Ordering::Relaxed);
                    wake_hidden_hwnd(hwnd);
                    ctx_icon.request_repaint();
                }
            }
        }));

        let ctx_menu = ctx;
        let sh_menu = shared;
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == id_open {
                sh_menu.push_event(UiEvent::ShowPopup);
                sh_menu.visible.store(true, Ordering::Relaxed);
                wake_hidden_hwnd(hwnd);
                ctx_menu.request_repaint();
            } else if event.id == id_power {
                let _ = cmd_tx.send(LedCmd::TogglePower);
            } else if event.id == id_ambi {
                let _ = cmd_tx.send(LedCmd::ToggleMode(LedMode::Ambilight));
            } else if event.id == id_music {
                let _ = cmd_tx.send(LedCmd::ToggleMode(LedMode::Music));
            } else if event.id == id_reconn {
                let _ = cmd_tx.send(LedCmd::ConnectAll);
            } else if event.id == id_folder {
                let _ = tx.send(TrayAction::OpenDataFolder);
                if sh_menu.visible.load(Ordering::Relaxed) {
                    ctx_menu.request_repaint();
                } else {
                    wake_hidden_hwnd(hwnd);
                }
            } else if event.id == id_quit {
                let _ = tx.send(TrayAction::Quit);
                if sh_menu.visible.load(Ordering::Relaxed) {
                    ctx_menu.request_repaint();
                } else {
                    wake_hidden_hwnd(hwnd);
                }
            }
        }));

        Ok(Self {
            tray,
            rx,
            item_open,
            item_power,
            item_ambi,
            item_music,
            item_reconn,
            item_folder,
            item_quit,
        })
    }

    pub fn set_lang(&self, lang: Lang) {
        self.item_open.set_text(lang.pick("Открыть mono.led", "Open mono.led"));
        self.item_power.set_text(lang.pick("Вкл / выкл ленту", "Toggle LED power"));
        self.item_ambi.set_text(lang.pick("Ambilight (экран)", "Ambilight (screen)"));
        self.item_music.set_text(lang.pick("Цветомузыка (звук)", "Music sync (audio)"));
        self.item_reconn.set_text(lang.pick("Переподключить BLE", "Reconnect BLE"));
        self.item_folder.set_text(lang.pick("Папка настроек", "Settings folder"));
        self.item_quit.set_text(lang.pick("Выход", "Quit"));
    }

    pub fn set_tooltip(&self, text: &str) {
        let _ = self.tray.set_tooltip(Some(text));
    }

    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(a) = self.rx.try_recv() {
            actions.push(a);
        }
        actions
    }
}

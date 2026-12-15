use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::i18n::Lang;
use crate::protocol::ChannelOrder;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedMode {
    Color,
    HwEffect,
    SwEffect,
    Ambilight,
    Music,
}

impl Default for LedMode {
    fn default() -> Self {
        Self::Color
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwEffect {
    Aurora,
    Breathing,
    RainbowWave,
    Fireplace,
    Ocean,
    Synthwave,
}

impl Default for SwEffect {
    fn default() -> Self {
        Self::Aurora
    }
}

impl SwEffect {
    pub const ALL: [SwEffect; 6] = [
        SwEffect::Aurora,
        SwEffect::Breathing,
        SwEffect::RainbowWave,
        SwEffect::Fireplace,
        SwEffect::Ocean,
        SwEffect::Synthwave,
    ];

    pub fn title(self, lang: Lang) -> &'static str {
        match self {
            SwEffect::Aurora => lang.pick("Полярное сияние", "Aurora"),
            SwEffect::Breathing => lang.pick("Плавное дыхание", "Breathing"),
            SwEffect::RainbowWave => lang.pick("Шёлковая радуга", "Silk Rainbow"),
            SwEffect::Fireplace => lang.pick("Уютный камин", "Fireplace"),
            SwEffect::Ocean => lang.pick("Глубокий океан", "Deep Ocean"),
            SwEffect::Synthwave => lang.pick("Синтвейв", "Synthwave"),
        }
    }

    pub fn desc(self, lang: Lang) -> &'static str {
        match self {
            SwEffect::Aurora => lang.pick("Изумруд · бирюза · фиолет", "Emerald · teal · violet"),
            SwEffect::Breathing => lang.pick("Пульсация выбранного цвета", "Soft pulse of current color"),
            SwEffect::RainbowWave => lang.pick("Плавный цикл 360° без рывков", "Silky 360° hue rotation"),
            SwEffect::Fireplace => lang.pick("Живое тёплое мерцание огня", "Organic warm ember flicker"),
            SwEffect::Ocean => lang.pick("Спокойные волны синего", "Calm cobalt & aqua tide"),
            SwEffect::Synthwave => lang.pick("Розовый · фиолет · циан", "Neon pink · violet · cyan"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AmbilightZone {
    Full,
    Edges,
    Top,
    Bottom,
    Left,
    Right,
    Center,
}

impl Default for AmbilightZone {
    fn default() -> Self {
        Self::Full
    }
}

impl AmbilightZone {
    pub const ALL: [AmbilightZone; 7] = [
        AmbilightZone::Full,
        AmbilightZone::Edges,
        AmbilightZone::Top,
        AmbilightZone::Bottom,
        AmbilightZone::Left,
        AmbilightZone::Right,
        AmbilightZone::Center,
    ];

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            AmbilightZone::Full => lang.pick("Весь экран", "Full"),
            AmbilightZone::Edges => lang.pick("Края", "Edges"),
            AmbilightZone::Top => lang.pick("Верх", "Top"),
            AmbilightZone::Bottom => lang.pick("Низ", "Bottom"),
            AmbilightZone::Left => lang.pick("Слева", "Left"),
            AmbilightZone::Right => lang.pick("Справа", "Right"),
            AmbilightZone::Center => lang.pick("Центр", "Center"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AmbilightAlgo {
    Background,
    Dominant,
    Vivid,
    Balanced,
}

impl Default for AmbilightAlgo {
    fn default() -> Self {
        Self::Background
    }
}

impl AmbilightAlgo {
    pub const ALL: [AmbilightAlgo; 4] = [
        AmbilightAlgo::Background,
        AmbilightAlgo::Dominant,
        AmbilightAlgo::Vivid,
        AmbilightAlgo::Balanced,
    ];

    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            AmbilightAlgo::Background => lang.pick("Фон", "Background"),
            AmbilightAlgo::Dominant => lang.pick("Доминирующий", "Dominant"),
            AmbilightAlgo::Vivid => lang.pick("Яркий", "Vivid"),
            AmbilightAlgo::Balanced => lang.pick("Мягкий", "Balanced"),
        }
    }

    pub fn tooltip(self, lang: Lang) -> &'static str {
        match self {
            AmbilightAlgo::Background => lang.pick(
                "Кластеризация Oklab: всегда держит основной цвет фона/атмосферы, игнорируя мелкие иконки и HUD",
                "Oklab clustering: locks onto the main scene background/atmosphere while ignoring small icons & HUD",
            ),
            AmbilightAlgo::Dominant => lang.pick(
                "Выбирает главный цветовой акцент сцены (сильнее приоритет насыщенным зонам)",
                "Locks onto the primary colorful light source or accent in the scene",
            ),
            AmbilightAlgo::Vivid => lang.pick(
                "Насыщенное перцептивное смешивание цветов экрана в Oklab",
                "Chroma-weighted perceptual blend across the screen in Oklab",
            ),
            AmbilightAlgo::Balanced => lang.pick(
                "Спокойное перцептивное усреднение всей сцены без резких акцентов",
                "Calm whole-frame perceptual average in Oklab",
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusicStyle {
    BassPulse,
    Spectrum,
    NeonBeat,
}

impl Default for MusicStyle {
    fn default() -> Self {
        Self::BassPulse
    }
}

impl MusicStyle {
    pub const ALL: [MusicStyle; 3] = [
        MusicStyle::BassPulse,
        MusicStyle::Spectrum,
        MusicStyle::NeonBeat,
    ];

    pub fn title(self, lang: Lang) -> &'static str {
        match self {
            MusicStyle::BassPulse => lang.pick("Бас-пульс", "Bass Pulse"),
            MusicStyle::Spectrum => lang.pick("Спектр RGB", "RGB Spectrum"),
            MusicStyle::NeonBeat => lang.pick("Неон-бит", "Neon Beat"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedDevice {
    pub address: String,
    pub name: String,
    #[serde(default)]
    pub ble_name: String,
    #[serde(default)]
    pub rgb_order: ChannelOrder,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColorPreset {
    pub id: String,
    pub name: String,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub brightness: u8,
    #[serde(default)]
    pub builtin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedState {
    #[serde(default = "default_true")]
    pub power: bool,
    #[serde(default)]
    pub mode: LedMode,
    #[serde(default = "default_r")]
    pub r: u8,
    #[serde(default = "default_g")]
    pub g: u8,
    #[serde(default = "default_b")]
    pub b: u8,
    #[serde(default = "default_brightness")]
    pub brightness: u8,
    #[serde(default = "default_kelvin")]
    pub kelvin: u32,
    #[serde(default = "default_hw_effect")]
    pub hw_effect: u8,
    #[serde(default = "default_hw_speed")]
    pub hw_speed: u8,
    #[serde(default)]
    pub sw_effect: SwEffect,
    #[serde(default = "default_sw_speed")]
    pub sw_speed: u8,
}

impl Default for LedState {
    fn default() -> Self {
        Self {
            power: true,
            mode: LedMode::Color,
            r: 255,
            g: 20,
            b: 147,
            brightness: 75,
            kelvin: 3200,
            hw_effect: 0x8A,
            hw_speed: 60,
            sw_effect: SwEffect::Aurora,
            sw_speed: 50,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbilightConfig {
    #[serde(default)]
    pub zone: AmbilightZone,
    #[serde(default)]
    pub algo: AmbilightAlgo,
    #[serde(default = "default_true")]
    pub ignore_black_bars: bool,
    #[serde(default = "default_true")]
    pub ignore_taskbar: bool,
    #[serde(default = "default_fps")]
    pub fps: u8,
    #[serde(default = "default_ambi_smooth")]
    pub smoothing: f32,
    #[serde(default = "default_sat")]
    pub saturation_boost: f32,
    #[serde(default = "default_gamma")]
    pub gamma: f32,
    #[serde(default = "default_ambi_min_br")]
    pub min_brightness: u8,
    #[serde(default = "default_primary_mon")]
    pub monitor_index: i32, // -1 = primary, -2 = all, 0.. = specific monitor
    #[serde(default = "default_wb_one")]
    pub wb_r: f32,
    #[serde(default = "default_wb_one")]
    pub wb_g: f32,
    #[serde(default = "default_wb_one")]
    pub wb_b: f32,
    #[serde(default = "default_true")]
    pub wb_apply_all: bool,
}

impl Default for AmbilightConfig {
    fn default() -> Self {
        Self {
            zone: AmbilightZone::Full,
            algo: AmbilightAlgo::Background,
            ignore_black_bars: true,
            ignore_taskbar: true,
            fps: 20,
            smoothing: 0.36,
            saturation_boost: 1.25,
            gamma: 1.75,
            min_brightness: 4,
            monitor_index: -1,
            wb_r: 1.0,
            wb_g: 1.0,
            wb_b: 1.0,
            wb_apply_all: true,
        }
    }
}

impl AmbilightConfig {
    /// Applies per-channel LED white-balance compensation when `wb_apply_all` is enabled.
    #[inline]
    pub fn calibrate_rgb(&self, r: u8, g: u8, b: u8) -> (u8, u8, u8) {
        if !self.wb_apply_all {
            return (r, g, b);
        }
        (
            (r as f32 * self.wb_r.clamp(0.25, 1.0)).round().clamp(0.0, 255.0) as u8,
            (g as f32 * self.wb_g.clamp(0.25, 1.0)).round().clamp(0.0, 255.0) as u8,
            (b as f32 * self.wb_b.clamp(0.25, 1.0)).round().clamp(0.0, 255.0) as u8,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusicConfig {
    #[serde(default)]
    pub style: MusicStyle,
    #[serde(default = "default_true")]
    pub auto_gain: bool,
    #[serde(default = "default_music_fps")]
    pub fps: u8,
    #[serde(default = "default_sens")]
    pub sensitivity: f32,
    #[serde(default = "default_attack")]
    pub attack: f32,
    #[serde(default = "default_release")]
    pub release: f32,
    #[serde(default = "default_min_br")]
    pub min_brightness: u8,
}

impl Default for MusicConfig {
    fn default() -> Self {
        Self {
            style: MusicStyle::BassPulse,
            auto_gain: true,
            fps: 18,
            sensitivity: 1.35,
            attack: 0.78,
            release: 0.38,
            min_brightness: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotkeyFlags {
    #[serde(default = "default_true")]
    pub power: bool,
    #[serde(default = "default_true")]
    pub popup: bool,
    #[serde(default = "default_true")]
    pub brightness: bool,
    #[serde(default = "default_true")]
    pub ambilight: bool,
    #[serde(default = "default_true")]
    pub music: bool,
}

impl Default for HotkeyFlags {
    fn default() -> Self {
        Self {
            power: true,
            popup: true,
            brightness: true,
            ambilight: true,
            music: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedSettings {
    #[serde(default)]
    pub lang: Lang,
    #[serde(default)]
    pub devices: Vec<SavedDevice>,
    #[serde(default)]
    pub state: LedState,
    #[serde(default)]
    pub ambilight: AmbilightConfig,
    #[serde(default)]
    pub music: MusicConfig,
    #[serde(default = "default_presets")]
    pub presets: Vec<ColorPreset>,
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    #[serde(default)]
    pub auto_hide_on_blur: bool,
    #[serde(default)]
    pub turn_off_on_quit: bool,
    #[serde(default = "default_true")]
    pub auto_power_on_lock_sleep: bool,
    #[serde(default = "default_true")]
    pub hotkeys_enabled: bool,
    #[serde(default)]
    pub hotkeys: HotkeyFlags,
    #[serde(default = "default_true")]
    pub check_updates: bool,
    #[serde(default)]
    pub skipped_update_tag: String,
}

impl Default for LedSettings {
    fn default() -> Self {
        Self {
            lang: Lang::detect_system(),
            devices: Vec::new(),
            state: LedState::default(),
            ambilight: AmbilightConfig::default(),
            music: MusicConfig::default(),
            presets: default_presets(),
            auto_connect: true,
            auto_hide_on_blur: false,
            turn_off_on_quit: false,
            auto_power_on_lock_sleep: true,
            hotkeys_enabled: true,
            hotkeys: HotkeyFlags::default(),
            check_updates: true,
            skipped_update_tag: String::new(),
        }
    }
}

impl LedSettings {
    pub fn data_dir() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        base.join("monoled")
    }

    pub fn config_path() -> PathBuf {
        Self::data_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if path.exists() {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                let clean = raw.trim_start_matches('\u{feff}');
                if let Ok(parsed) = serde_json::from_str::<Self>(clean) {
                    return parsed;
                }
            }
            // Do not overwrite an existing unreadable/locked config file
            return Self::default();
        }
        let def = Self::default();
        def.save();
        def
    }

    pub fn save(&self) {
        let dir = Self::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = Self::config_path();
        let tmp = dir.join("config.json.tmp");
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DeviceStatus {
    pub address: String,
    pub name: String,
    pub ble_name: String,
    pub rgb_order: ChannelOrder,
    pub enabled: bool,
    pub connected: bool,
    pub connecting: bool,
    pub last_error: String,
}

#[derive(Debug, Clone)]
pub struct ScannedDevice {
    pub address: String,
    pub name: String,
    pub rssi: i16,
    pub is_lotus: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MonitorInfoItem {
    pub index: i32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub work_left: i32,
    pub work_top: i32,
    pub work_width: i32,
    pub work_height: i32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioMetrics {
    pub level: f32,
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub beat: f32,
    pub is_fft: bool,
}

#[derive(Debug, Clone, Default)]
pub struct BleSnapshot {
    pub connected: bool,
    pub connecting: bool,
    pub connected_count: usize,
    pub scanning: bool,
    pub devices: Vec<DeviceStatus>,
    pub scanned: Vec<ScannedDevice>,
    pub live_rgb: (u8, u8, u8),
    pub audio: AudioMetrics,
    pub sleep_remaining_secs: u64,
    pub audio_device_name: String,
}

fn default_true() -> bool { true }
fn default_r() -> u8 { 255 }
fn default_g() -> u8 { 20 }
fn default_b() -> u8 { 147 }
fn default_brightness() -> u8 { 75 }
fn default_kelvin() -> u32 { 3200 }
fn default_hw_effect() -> u8 { 0x8A }
fn default_hw_speed() -> u8 { 60 }
fn default_sw_speed() -> u8 { 50 }
fn default_fps() -> u8 { 20 }
fn default_ambi_smooth() -> f32 { 0.36 }
fn default_sat() -> f32 { 1.25 }
fn default_gamma() -> f32 { 1.75 }
fn default_ambi_min_br() -> u8 { 4 }
fn default_wb_one() -> f32 { 1.0 }
fn default_min_br() -> u8 { 10 }
fn default_primary_mon() -> i32 { -1 }
fn default_music_fps() -> u8 { 18 }
fn default_sens() -> f32 { 1.35 }
fn default_attack() -> f32 { 0.78 }
fn default_release() -> f32 { 0.38 }

pub fn default_presets() -> Vec<ColorPreset> {
    vec![
        ColorPreset { id: "p-white".into(), name: "Pure White".into(), r: 255, g: 255, b: 255, brightness: 85, builtin: true },
        ColorPreset { id: "p-warm".into(), name: "Warm Cozy".into(), r: 255, g: 147, b: 41, brightness: 65, builtin: true },
        ColorPreset { id: "p-pink".into(), name: "Neon Pink".into(), r: 255, g: 20, b: 147, brightness: 75, builtin: true },
        ColorPreset { id: "p-violet".into(), name: "Cyber Violet".into(), r: 148, g: 0, b: 255, brightness: 80, builtin: true },
        ColorPreset { id: "p-cyan".into(), name: "Ice Cyan".into(), r: 0, g: 225, b: 255, brightness: 75, builtin: true },
        ColorPreset { id: "p-sunset".into(), name: "Sunset".into(), r: 255, g: 68, b: 24, brightness: 70, builtin: true },
        ColorPreset { id: "p-emerald".into(), name: "Emerald".into(), r: 0, g: 255, b: 128, brightness: 70, builtin: true },
        ColorPreset { id: "p-night".into(), name: "Night Blue".into(), r: 24, g: 72, b: 255, brightness: 40, builtin: true },
        ColorPreset { id: "p-crimson".into(), name: "Crimson".into(), r: 255, g: 0, b: 38, brightness: 85, builtin: true },
    ]
}

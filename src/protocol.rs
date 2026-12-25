use serde::{Deserialize, Serialize};

use crate::i18n::Lang;

pub const SERVICE_FFF0: u128 = 0x0000fff0_0000_1000_8000_00805f9b34fb;
pub const CHAR_FFF3: u128 = 0x0000fff3_0000_1000_8000_00805f9b34fb;

const KNOWN_PREFIXES: &[&str] = &[
    "ELK-BLEDOM",
    "ELK-BLEDDM",
    "ELK-BLEDOB",
    "ELK-HR",
    "ELK-LAMP",
    "MELK-",
    "LEDBLE",
    "LED_DMX",
    "LOTUS",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelOrder {
    RGB,
    RBG,
    GRB,
    GBR,
    BRG,
    BGR,
}

impl Default for ChannelOrder {
    fn default() -> Self {
        Self::RGB
    }
}

impl ChannelOrder {
    pub const ALL: [ChannelOrder; 6] = [
        ChannelOrder::RGB,
        ChannelOrder::RBG,
        ChannelOrder::GRB,
        ChannelOrder::GBR,
        ChannelOrder::BRG,
        ChannelOrder::BGR,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ChannelOrder::RGB => "RGB",
            ChannelOrder::RBG => "RBG",
            ChannelOrder::GRB => "GRB",
            ChannelOrder::GBR => "GBR",
            ChannelOrder::BRG => "BRG",
            ChannelOrder::BGR => "BGR",
        }
    }

    pub fn remap(self, r: u8, g: u8, b: u8) -> (u8, u8, u8) {
        match self {
            ChannelOrder::RGB => (r, g, b),
            ChannelOrder::RBG => (r, b, g),
            ChannelOrder::GRB => (g, r, b),
            ChannelOrder::GBR => (g, b, r),
            ChannelOrder::BRG => (b, r, g),
            ChannelOrder::BGR => (b, g, r),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HardwareEffect {
    pub code: u8,
    pub ru: &'static str,
    pub en: &'static str,
}

impl HardwareEffect {
    pub fn name(&self, lang: Lang) -> &'static str {
        lang.pick(self.ru, self.en)
    }
}

pub const HARDWARE_EFFECTS: &[HardwareEffect] = &[
    HardwareEffect { code: 0x8A, ru: "Радуга (7 цветов плавно)", en: "7-Color Crossfade" },
    HardwareEffect { code: 0x89, ru: "Перелив RGB (3 цвета)", en: "RGB Crossfade" },
    HardwareEffect { code: 0x92, ru: "Перелив Красный / Зелёный", en: "Red / Green Fade" },
    HardwareEffect { code: 0x93, ru: "Перелив Красный / Синий", en: "Red / Blue Fade" },
    HardwareEffect { code: 0x94, ru: "Перелив Зелёный / Синий", en: "Green / Blue Fade" },
    HardwareEffect { code: 0x8B, ru: "Дыхание: Красный", en: "Fade Red" },
    HardwareEffect { code: 0x8C, ru: "Дыхание: Зелёный", en: "Fade Green" },
    HardwareEffect { code: 0x8D, ru: "Дыхание: Синий", en: "Fade Blue" },
    HardwareEffect { code: 0x8E, ru: "Дыхание: Жёлтый", en: "Fade Yellow" },
    HardwareEffect { code: 0x8F, ru: "Дыхание: Бирюзовый", en: "Fade Cyan" },
    HardwareEffect { code: 0x90, ru: "Дыхание: Фиолетовый", en: "Fade Purple" },
    HardwareEffect { code: 0x91, ru: "Дыхание: Белый", en: "Fade White" },
    HardwareEffect { code: 0x88, ru: "Смена 7 цветов (резко)", en: "7-Color Jump" },
    HardwareEffect { code: 0x87, ru: "Смена RGB (резко)", en: "RGB Jump" },
    HardwareEffect { code: 0x95, ru: "Стробоскоп (7 цветов)", en: "7-Color Strobe" },
    HardwareEffect { code: 0x96, ru: "Вспышки: Красный", en: "Blink Red" },
    HardwareEffect { code: 0x97, ru: "Вспышки: Зелёный", en: "Blink Green" },
    HardwareEffect { code: 0x98, ru: "Вспышки: Синий", en: "Blink Blue" },
    HardwareEffect { code: 0x99, ru: "Вспышки: Жёлтый", en: "Blink Yellow" },
    HardwareEffect { code: 0x9A, ru: "Вспышки: Бирюзовый", en: "Blink Cyan" },
    HardwareEffect { code: 0x9B, ru: "Вспышки: Фиолетовый", en: "Blink Purple" },
    HardwareEffect { code: 0x9C, ru: "Вспышки: Белый", en: "Blink White" },
];

pub fn cmd_power(on: bool) -> [u8; 9] {
    if on {
        [0x7E, 0x04, 0x04, 0xF0, 0x00, 0x01, 0xFF, 0x00, 0xEF]
    } else {
        [0x7E, 0x04, 0x04, 0x00, 0x00, 0x00, 0xFF, 0x00, 0xEF]
    }
}

pub fn cmd_color(r: u8, g: u8, b: u8, order: ChannelOrder) -> [u8; 9] {
    let (c1, c2, c3) = order.remap(r, g, b);
    [0x7E, 0x07, 0x05, 0x03, c1, c2, c3, 0x10, 0xEF]
}

pub fn cmd_brightness(percent: u8) -> [u8; 9] {
    let val = percent.min(100);
    [0x7E, 0x04, 0x01, val, 0xFF, 0xFF, 0xFF, 0x00, 0xEF]
}

pub fn cmd_effect(code: u8) -> [u8; 9] {
    let c = code.clamp(0x80, 0x9C);
    [0x7E, 0x05, 0x03, c, 0x03, 0xFF, 0xFF, 0x00, 0xEF]
}

pub fn cmd_effect_speed(percent: u8) -> [u8; 9] {
    let val = percent.min(100);
    [0x7E, 0x04, 0x02, val, 0xFF, 0xFF, 0xFF, 0x00, 0xEF]
}

pub fn is_lotus_name(name: &str) -> bool {
    let upper = name.trim().to_uppercase();
    if upper.is_empty() {
        return false;
    }
    KNOWN_PREFIXES.iter().any(|p| upper.starts_with(p))
}

pub fn format_mac(addr: u64) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        (addr >> 40) & 0xFF,
        (addr >> 32) & 0xFF,
        (addr >> 24) & 0xFF,
        (addr >> 16) & 0xFF,
        (addr >> 8) & 0xFF,
        addr & 0xFF
    )
}

pub fn parse_mac(mac: &str) -> Option<u64> {
    let cleaned: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if cleaned.len() != 12 {
        return None;
    }
    u64::from_str_radix(&cleaned, 16).ok()
}

pub fn kelvin_to_rgb(kelvin: u32) -> (u8, u8, u8) {
    let temp = (kelvin.clamp(1800, 10000) as f32) / 100.0;
    let (r, g, b) = if temp <= 66.0 {
        let g = 99.4708 * temp.max(1.0).ln() - 161.11957;
        let b = if temp <= 19.0 {
            0.0
        } else {
            138.51773 * (temp - 10.0).ln() - 305.0448
        };
        (255.0, g, b)
    } else {
        let r = 329.69873 * (temp - 60.0).powf(-0.13320476);
        let g = 288.12216 * (temp - 60.0).powf(-0.07551485);
        (r, g, 255.0)
    };
    (
        r.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        b.round().clamp(0.0, 255.0) as u8,
    )
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(1.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    (
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let d = max - min;
    let s = if max == 0.0 { 0.0 } else { d / max };
    let h = if d == 0.0 {
        0.0
    } else if (max - rf).abs() < 1e-6 {
        ((gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }) / 6.0
    } else if (max - gf).abs() < 1e-6 {
        ((bf - rf) / d + 2.0) / 6.0
    } else {
        ((rf - gf) / d + 4.0) / 6.0
    };
    (h.rem_euclid(1.0), s, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_parse_and_format_roundtrip() {
        let raw = parse_mac("be:ff:01:02:03:04").unwrap();
        assert_eq!(format_mac(raw), "BE:FF:01:02:03:04");
        assert!(parse_mac("not-a-mac").is_none());
        assert!(parse_mac("1234").is_none());
    }

    #[test]
    fn channel_order_and_hsv_roundtrip() {
        assert_eq!(ChannelOrder::GRB.remap(10, 20, 30), (20, 10, 30));
        assert_eq!(ChannelOrder::BGR.remap(10, 20, 30), (30, 20, 10));
        let (h, s, v) = rgb_to_hsv(255, 128, 0);
        let (r, g, b) = hsv_to_rgb(h, s, v);
        assert!((r as i16 - 255).abs() <= 1);
        assert!((g as i16 - 128).abs() <= 1);
        assert_eq!(b, 0);
        assert!(is_lotus_name("ELK-BLEDOM01"));
        assert!(!is_lotus_name(""));
    }

    #[test]
    fn kelvin_bounds_are_valid_rgb() {
        let warm = kelvin_to_rgb(1800);
        let cool = kelvin_to_rgb(10000);
        assert_eq!(warm.0, 255);
        assert!(warm.2 < 40);
        assert_eq!(cool.2, 255);
    }
}

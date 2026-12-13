//! Ultra-fast native Win32 GDI Ambilight screen sampler (<0.5 ms per frame, zero heap allocs).

use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, COLORONCOLOR, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::model::{AmbilightAlgo, AmbilightConfig, AmbilightZone, MonitorInfoItem};
use crate::protocol::{hsv_to_rgb, rgb_to_hsv};

const GRID_W: usize = 64;
const GRID_H: usize = 36;

pub struct ScreenSampler {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    pixels: Vec<u8>, // BGRA 64*36*4
}

impl ScreenSampler {
    pub fn new() -> Option<Self> {
        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bitmap = CreateCompatibleBitmap(screen_dc, GRID_W as i32, GRID_H as i32);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            if mem_dc.is_null() || bitmap.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                if !mem_dc.is_null() {
                    DeleteDC(mem_dc);
                }
                return None;
            }
            let old_obj = SelectObject(mem_dc, bitmap);
            SetStretchBltMode(mem_dc, COLORONCOLOR as i32);
            Some(Self {
                mem_dc,
                bitmap,
                old_obj,
                pixels: vec![0u8; GRID_W * GRID_H * 4],
            })
        }
    }

    pub fn sample(
        &mut self,
        monitors: &[MonitorInfoItem],
        cfg: &AmbilightConfig,
    ) -> Option<(u8, u8, u8)> {
        let (mon_x, mon_y, mon_w, mon_h) = resolve_monitor_rect(monitors, cfg.monitor_index);
        let (sx, sy, sw, sh) = crop_zone_rect(mon_x, mon_y, mon_w, mon_h, cfg.zone);

        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return None;
            }
            let ok = StretchBlt(
                self.mem_dc,
                0,
                0,
                GRID_W as i32,
                GRID_H as i32,
                screen_dc,
                sx,
                sy,
                sw,
                sh,
                SRCCOPY,
            );
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            if ok == 0 {
                return None;
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: GRID_W as i32,
                    biHeight: -(GRID_H as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };

            // MSDN requires the bitmap to NOT be selected into the DC when calling GetDIBits
            SelectObject(self.mem_dc, self.old_obj);
            let rows = GetDIBits(
                self.mem_dc,
                self.bitmap,
                0,
                GRID_H as u32,
                self.pixels.as_mut_ptr() as *mut _,
                &mut bmi,
                DIB_RGB_COLORS,
            );
            SelectObject(self.mem_dc, self.bitmap);
            if rows == 0 {
                return None;
            }
        }

        let (r, g, b) = extract_color(&self.pixels, cfg);
        Some((r, g, b))
    }
}

impl Drop for ScreenSampler {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_null() && !self.old_obj.is_null() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
            }
        }
    }
}

fn resolve_monitor_rect(monitors: &[MonitorInfoItem], index: i32) -> (i32, i32, i32, i32) {
    if index == -2 {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            return (x, y, w, h);
        }
    }
    if index >= 0 {
        if let Some(m) = monitors.iter().find(|m| m.index == index) {
            return (m.left, m.top, m.width, m.height);
        }
    }
    if let Some(prim) = monitors.iter().find(|m| m.is_primary) {
        return (prim.left, prim.top, prim.width, prim.height);
    }
    if let Some(first) = monitors.first() {
        return (first.left, first.top, first.width, first.height);
    }
    (0, 0, 1920, 1080)
}

fn crop_zone_rect(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    zone: AmbilightZone,
) -> (i32, i32, i32, i32) {
    match zone {
        AmbilightZone::Full | AmbilightZone::Edges => (x, y, w, h),
        AmbilightZone::Top => (x, y, w, (h * 30 / 100).max(1)),
        AmbilightZone::Bottom => {
            let bh = (h * 30 / 100).max(1);
            (x, y + h - bh, w, bh)
        }
        AmbilightZone::Left => (x, y, (w * 28 / 100).max(1), h),
        AmbilightZone::Right => {
            let rw = (w * 28 / 100).max(1);
            (x + w - rw, y, rw, h)
        }
        AmbilightZone::Center => {
            let cw = (w * 52 / 100).max(1);
            let ch = (h * 52 / 100).max(1);
            (x + (w - cw) / 2, y + (h - ch) / 2, cw, ch)
        }
    }
}

fn extract_color(bgra: &[u8], cfg: &AmbilightConfig) -> (u8, u8, u8) {
    let edges_only = cfg.zone == AmbilightZone::Edges;
    let margin_x = GRID_W / 5;
    let margin_y = GRID_H / 5;

    let mut r_sum = 0.0_f32;
    let mut g_sum = 0.0_f32;
    let mut b_sum = 0.0_f32;
    let mut w_sum = 0.0_f32;

    // 12-sector hue histogram for Dominant algorithm
    let mut bins_w = [0.0_f32; 12];
    let mut bins_r = [0.0_f32; 12];
    let mut bins_g = [0.0_f32; 12];
    let mut bins_b = [0.0_f32; 12];

    let mut lit_count = 0usize;
    let mut fallback_r = 0.0_f32;
    let mut fallback_g = 0.0_f32;
    let mut fallback_b = 0.0_f32;
    let mut total_count = 0.0_f32;

    for y in 0..GRID_H {
        for x in 0..GRID_W {
            if edges_only
                && x >= margin_x
                && x < GRID_W - margin_x
                && y >= margin_y
                && y < GRID_H - margin_y
            {
                continue;
            }
            let idx = (y * GRID_W + x) * 4;
            let b = bgra[idx] as f32;
            let g = bgra[idx + 1] as f32;
            let r = bgra[idx + 2] as f32;

            fallback_r += r;
            fallback_g += g;
            fallback_b += b;
            total_count += 1.0;

            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);

            if cfg.ignore_black_bars && max_c < 18.0 {
                continue;
            }
            lit_count += 1;

            let sat = if max_c > 0.5 { (max_c - min_c) / max_c } else { 0.0 };
            let val = max_c / 255.0;

            match cfg.algo {
                AmbilightAlgo::Vivid => {
                    let w = (0.20 + sat * sat * 3.4) * (0.28 + val * 0.72);
                    r_sum += r * w;
                    g_sum += g * w;
                    b_sum += b * w;
                    w_sum += w;
                }
                AmbilightAlgo::Balanced => {
                    let w = (0.65 + sat * 0.8) * (0.4 + val * 0.6);
                    r_sum += r * w;
                    g_sum += g * w;
                    b_sum += b * w;
                    w_sum += w;
                }
                AmbilightAlgo::Dominant => {
                    let w_all = 0.25 + val * 0.75;
                    r_sum += r * w_all;
                    g_sum += g * w_all;
                    b_sum += b * w_all;
                    w_sum += w_all;

                    if sat > 0.16 {
                        let (h, _, _) = rgb_to_hsv(r as u8, g as u8, b as u8);
                        let bin = ((h * 12.0).floor() as usize).min(11);
                        let bw = sat * sat * (0.35 + val * 0.65);
                        bins_w[bin] += bw;
                        bins_r[bin] += r * bw;
                        bins_g[bin] += g * bw;
                        bins_b[bin] += b * bw;
                    }
                }
            }
        }
    }

    let (mut rf, mut gf, mut bf) = if lit_count < 16 || w_sum <= 1e-4 {
        if total_count > 0.0 {
            (
                fallback_r / total_count,
                fallback_g / total_count,
                fallback_b / total_count,
            )
        } else {
            (0.0, 0.0, 0.0)
        }
    } else if cfg.algo == AmbilightAlgo::Dominant {
        // Pick strongest 3-adjacent hue neighborhood if chromatic content exists
        let mut best_bin = 0usize;
        let mut best_score = 0.0_f32;
        for i in 0..12 {
            let prev = (i + 11) % 12;
            let next = (i + 1) % 12;
            let score = bins_w[i] + 0.45 * (bins_w[prev] + bins_w[next]);
            if score > best_score {
                best_score = score;
                best_bin = i;
            }
        }
        if best_score > 1.8 {
            let prev = (best_bin + 11) % 12;
            let next = (best_bin + 1) % 12;
            let tw = bins_w[best_bin] + 0.45 * (bins_w[prev] + bins_w[next]);
            let tr = bins_r[best_bin] + 0.45 * (bins_r[prev] + bins_r[next]);
            let tg = bins_g[best_bin] + 0.45 * (bins_g[prev] + bins_g[next]);
            let tb = bins_b[best_bin] + 0.45 * (bins_b[prev] + bins_b[next]);
            (tr / tw, tg / tw, tb / tw)
        } else {
            (r_sum / w_sum, g_sum / w_sum, b_sum / w_sum)
        }
    } else {
        (r_sum / w_sum, g_sum / w_sum, b_sum / w_sum)
    };

    // Saturation boost in HSV space
    let (h, s, v) = rgb_to_hsv(
        rf.round().clamp(0.0, 255.0) as u8,
        gf.round().clamp(0.0, 255.0) as u8,
        bf.round().clamp(0.0, 255.0) as u8,
    );
    let boosted_s = (s * cfg.saturation_boost.clamp(0.6, 2.5)).clamp(0.0, 1.0);
    let (br, bg, bb) = hsv_to_rgb(h, boosted_s, v);

    // LED gamma correction so dark/mid tones stay vivid and accurate on RGB strips
    let gamma = cfg.gamma.clamp(0.5, 2.4);
    rf = ((br as f32 / 255.0).powf(gamma) * 255.0).clamp(0.0, 255.0);
    gf = ((bg as f32 / 255.0).powf(gamma) * 255.0).clamp(0.0, 255.0);
    bf = ((bb as f32 / 255.0).powf(gamma) * 255.0).clamp(0.0, 255.0);

    // Apply dark-scene ambient floor
    let floor = (cfg.min_brightness as f32 / 100.0) * 255.0;
    let peak = rf.max(gf).max(bf);
    if peak < floor {
        if peak > 2.0 {
            let scale = floor / peak;
            rf = (rf * scale).min(255.0);
            gf = (gf * scale).min(255.0);
            bf = (bf * scale).min(255.0);
        } else {
            rf = floor * 0.7;
            gf = floor * 0.7;
            bf = floor * 0.85;
        }
    }

    (
        rf.round().clamp(0.0, 255.0) as u8,
        gf.round().clamp(0.0, 255.0) as u8,
        bf.round().clamp(0.0, 255.0) as u8,
    )
}

//! Perceptual Oklab Background Ambilight engine with native Win32 HALFTONE GDI capture.
//!
//! Designed for single-zone RGB LED strips (ELK-BLEDOM / Lotus Lantern):
//! - Area-averaged `HALFTONE` downsampling (eliminates nearest-neighbor aliasing flicker).
//! - Automatic geometric letterbox/pillarbox cropping & non-fullscreen Windows taskbar skip.
//! - Spatial smoothness map (local Oklab gradient) to separate true scene background from
//!   text, subtitles, HUD overlays, and UI icons.
//! - Deterministic `K = 6` Oklab K-Means clustering with area gating, winner hysteresis,
//!   same-hue companion merging, and scene-cut adaptive `dt`-based Oklab smoothing.
//! - End-to-end `f32` color pipeline with hue-preserving chroma gamut clipping, natural
//!   dark-scene dimming, LED gamma correction, and per-channel LED white balance.

use std::time::Instant;

use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::model::{AmbilightAlgo, AmbilightConfig, AmbilightZone, MonitorInfoItem};
use crate::win_api::is_monitor_fullscreen;

pub const GRID_W: usize = 64;
pub const GRID_H: usize = 36;
const GRID_LEN: usize = GRID_W * GRID_H;
const K_CLUSTERS: usize = 6;
const KMEANS_ITERS: usize = 5;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AmbilightSample {
    /// Gamma-corrected & white-balanced RGB ready to send over BLE to the LED strip.
    pub led_rgb: (u8, u8, u8),
    /// Perceptual sRGB color for the UI live preview swatch.
    pub preview_rgb: (u8, u8, u8),
}

pub struct ScreenSampler {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    pixels: Vec<u8>, // BGRA 64*36*4
    processor: AmbilightProcessor,
    last_sample_at: Option<Instant>,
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
            SetStretchBltMode(mem_dc, HALFTONE as i32);
            SetBrushOrgEx(mem_dc, 0, 0, std::ptr::null_mut());
            Some(Self {
                mem_dc,
                bitmap,
                old_obj,
                pixels: vec![0u8; GRID_LEN * 4],
                processor: AmbilightProcessor::new(),
                last_sample_at: None,
            })
        }
    }

    pub fn reset_temporal(&mut self) {
        self.processor.reset();
        self.last_sample_at = None;
    }

    pub fn sample(
        &mut self,
        monitors: &[MonitorInfoItem],
        cfg: &AmbilightConfig,
    ) -> Option<AmbilightSample> {
        let (mon_x, mon_y, mon_w, mon_h) = resolve_capture_rect(monitors, cfg);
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

        let now = Instant::now();
        let dt = self
            .last_sample_at
            .map(|t| (now - t).as_secs_f32())
            .unwrap_or(0.05)
            .clamp(0.01, 0.25);
        self.last_sample_at = Some(now);

        Some(self.processor.process_bgra(&self.pixels, cfg, dt))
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

/// Resolves the target monitor rectangle and excludes the Windows taskbar work-area strip
/// when `ignore_taskbar` is enabled and no fullscreen application covers that monitor.
fn resolve_capture_rect(monitors: &[MonitorInfoItem], cfg: &AmbilightConfig) -> (i32, i32, i32, i32) {
    if cfg.monitor_index == -2 {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            return (x, y, w, h);
        }
    }

    let mon = if cfg.monitor_index >= 0 {
        monitors.iter().find(|m| m.index == cfg.monitor_index)
    } else {
        None
    }
    .or_else(|| monitors.iter().find(|m| m.is_primary))
    .or_else(|| monitors.first());

    if let Some(m) = mon {
        let has_work = m.work_width > 0 && m.work_height > 0;
        let use_work = cfg.ignore_taskbar
            && has_work
            && !is_monitor_fullscreen(m.left, m.top, m.width, m.height);
        if use_work {
            return (m.work_left, m.work_top, m.work_width, m.work_height);
        }
        return (m.left, m.top, m.width, m.height);
    }

    (0, 0, 1920, 1080)
}

fn crop_zone_rect(x: i32, y: i32, w: i32, h: i32, zone: AmbilightZone) -> (i32, i32, i32, i32) {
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

/// Pure, zero-allocation-per-frame perceptual Ambilight color extractor and temporal filter.
pub struct AmbilightProcessor {
    srgb_lut: [f32; 256],
    // Reusable scratch buffers (zero heap allocs per frame)
    grid_ok: Vec<[f32; 3]>,
    active_ok: Vec<[f32; 3]>,
    active_bg_w: Vec<f32>,
    active_smooth: Vec<f32>,
    active_border: Vec<bool>,
    assignments: Vec<u8>,

    // Temporal state
    prev_centroids: [[f32; 3]; K_CLUSTERS],
    prev_centroid_w: [f32; K_CLUSTERS],
    has_prev_centroids: bool,
    locked_ok: Option<[f32; 3]>,
    prev_quads: Option<[[f32; 3]; 4]>,
    smooth_ok: Option<[f32; 3]>,
}

impl AmbilightProcessor {
    pub fn new() -> Self {
        let mut srgb_lut = [0.0_f32; 256];
        for (i, slot) in srgb_lut.iter_mut().enumerate() {
            let c = i as f32 / 255.0;
            *slot = if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            };
        }
        Self {
            srgb_lut,
            grid_ok: vec![[0.0; 3]; GRID_LEN],
            active_ok: Vec::with_capacity(GRID_LEN),
            active_bg_w: Vec::with_capacity(GRID_LEN),
            active_smooth: Vec::with_capacity(GRID_LEN),
            active_border: Vec::with_capacity(GRID_LEN),
            assignments: Vec::with_capacity(GRID_LEN),
            prev_centroids: [[0.0; 3]; K_CLUSTERS],
            prev_centroid_w: [0.0; K_CLUSTERS],
            has_prev_centroids: false,
            locked_ok: None,
            prev_quads: None,
            smooth_ok: None,
        }
    }

    pub fn reset(&mut self) {
        self.has_prev_centroids = false;
        self.locked_ok = None;
        self.prev_quads = None;
        self.smooth_ok = None;
    }

    pub fn process_bgra(
        &mut self,
        bgra: &[u8],
        cfg: &AmbilightConfig,
        dt_secs: f32,
    ) -> AmbilightSample {
        debug_assert!(bgra.len() >= GRID_LEN * 4);

        // 1. Geometric letterbox / pillarbox cropping (preserves dark interior pixels!)
        let (x0, x1, y0, y1) = if cfg.ignore_black_bars {
            detect_active_bounds(bgra)
        } else {
            (0, GRID_W, 0, GRID_H)
        };
        let aw = (x1 - x0).max(1);
        let ah = (y1 - y0).max(1);

        // 2. Convert active region pixels into Oklab once
        for y in y0..y1 {
            let row_off = y * GRID_W;
            for x in x0..x1 {
                let g_idx = row_off + x;
                let p_idx = g_idx * 4;
                let lr = self.srgb_lut[bgra[p_idx + 2] as usize];
                let lg = self.srgb_lut[bgra[p_idx + 1] as usize];
                let lb = self.srgb_lut[bgra[p_idx] as usize];
                self.grid_ok[g_idx] = linear_rgb_to_oklab(lr, lg, lb);
            }
        }

        // 3. Build active pixel list with spatial smoothness, border flag & 4-quadrant scene signature
        self.active_ok.clear();
        self.active_bg_w.clear();
        self.active_smooth.clear();
        self.active_border.clear();

        let edges_only = cfg.zone == AmbilightZone::Edges;
        let margin_x = aw / 5;
        let margin_y = ah / 5;
        let use_ambient_prior =
            cfg.zone == AmbilightZone::Full && cfg.algo == AmbilightAlgo::Background;

        let mut quad_sum = [[0.0_f32; 3]; 4];
        let mut quad_cnt = [0.0_f32; 4];
        let mut non_black_count = 0usize;

        let mid_x = x0 + aw / 2;
        let mid_y = y0 + ah / 2;
        let denom_x = (aw.saturating_sub(1)).max(1) as f32;
        let denom_y = (ah.saturating_sub(1)).max(1) as f32;

        for y in y0..y1 {
            let ly = y - y0;
            let y_up = if y > y0 { y - 1 } else { y };
            let y_dn = if y + 1 < y1 { y + 1 } else { y };
            let v = ly as f32 / denom_y;

            for x in x0..x1 {
                let lx = x - x0;
                if edges_only
                    && lx >= margin_x
                    && lx < aw - margin_x
                    && ly >= margin_y
                    && ly < ah - margin_y
                {
                    continue;
                }

                let ok = self.grid_ok[y * GRID_W + x];
                if ok[0] > 0.155 {
                    non_black_count += 1;
                }

                let qi = ((y >= mid_y) as usize) * 2 + ((x >= mid_x) as usize);
                quad_sum[qi][0] += ok[0];
                quad_sum[qi][1] += ok[1];
                quad_sum[qi][2] += ok[2];
                quad_cnt[qi] += 1.0;

                // Local Oklab gradient: smooth background ≈ 0.0, text/HUD/icons ≈ 0.15..0.55
                let x_lt = if x > x0 { x - 1 } else { x };
                let x_rt = if x + 1 < x1 { x + 1 } else { x };
                let dx = oklab_dist(
                    self.grid_ok[y * GRID_W + x_rt],
                    self.grid_ok[y * GRID_W + x_lt],
                );
                let dy = oklab_dist(
                    self.grid_ok[y_dn * GRID_W + x],
                    self.grid_ok[y_up * GRID_W + x],
                );
                let grad = 0.5 * (dx + dy);
                let smoothness = 1.0 / (1.0 + (grad * 14.0).powi(2));

                let u = lx as f32 / denom_x;
                let spatial_prior = if use_ambient_prior {
                    let du = (u - 0.5).abs() * 2.0;
                    let dv = (v - 0.5).abs() * 2.0;
                    let edge_d = du.max(dv);
                    let mut w = 0.78 + 0.52 * edge_d;
                    if v < 0.35 {
                        w *= 1.12; // Sky / upper backdrop bias
                    }
                    if v > 0.86 && u > 0.14 && u < 0.86 {
                        w *= 0.55; // Subtitles / progress bar / game hotbar dampening
                    }
                    if (u < 0.10 || u > 0.90) && (v < 0.10 || v > 0.90) {
                        w *= 0.62; // Corner HUD / FPS counters / watermarks
                    }
                    w
                } else {
                    1.0
                };

                // Outer background ring (top, left, right, lower side flanks — skips bottom-center subtitles)
                let is_border =
                    u < 0.22 || u > 0.78 || v < 0.24 || (v > 0.80 && (u < 0.25 || u > 0.75));

                // Background-weighted mass of this cell
                let bg_w = (0.14 + 0.86 * smoothness) * spatial_prior;

                self.active_ok.push(ok);
                self.active_bg_w.push(bg_w);
                self.active_smooth.push(smoothness);
                self.active_border.push(is_border);
            }
        }

        let n_active = self.active_ok.len();
        if n_active == 0 {
            return AmbilightSample::default();
        }

        // 4. Scene-cut detection via 4-quadrant Oklab signature
        let mut quads = [[0.0_f32; 3]; 4];
        for i in 0..4 {
            if quad_cnt[i] > 0.0 {
                quads[i] = [
                    quad_sum[i][0] / quad_cnt[i],
                    quad_sum[i][1] / quad_cnt[i],
                    quad_sum[i][2] / quad_cnt[i],
                ];
            }
        }
        let scene_delta = if let Some(prev_q) = self.prev_quads {
            let mut sum = 0.0_f32;
            for i in 0..4 {
                sum += oklab_dist(quads[i], prev_q[i]);
            }
            sum * 0.25
        } else {
            0.0
        };
        self.prev_quads = Some(quads);
        let hard_scene_cut = scene_delta > 0.18;

        // 5. Extract target Oklab color according to selected algorithm
        let mut target_ok = match cfg.algo {
            AmbilightAlgo::Background => {
                self.extract_clustered_oklab(true, cfg.zone == AmbilightZone::Full, hard_scene_cut)
            }
            AmbilightAlgo::Dominant => {
                self.extract_clustered_oklab(false, cfg.zone == AmbilightZone::Full, hard_scene_cut)
            }
            AmbilightAlgo::Vivid => self.extract_vivid_oklab(),
            AmbilightAlgo::Balanced => self.extract_balanced_oklab(),
        };

        // 6. Natural dimming envelope when the whole frame fades to pitch black
        // (keeps dark-mode apps and moody night scenes vivid, while smoothly dimming black screens)
        let non_black_frac = non_black_count as f32 / n_active as f32;
        let frame_activity = smoothstep(0.03, 0.20, non_black_frac);
        if frame_activity < 1.0 {
            target_ok[0] *= frame_activity;
            target_ok[1] *= frame_activity;
            target_ok[2] *= frame_activity;
        }

        // 7. Time-based (dt-independent) perceptual Oklab smoothing with scene-cut acceleration
        let smooth_val = cfg.smoothing.clamp(0.05, 0.88);
        let base_tau = 0.03 + 0.95 * smooth_val * smooth_val;
        let cut_boost = 1.0 + 2.4 * smoothstep(0.06, 0.24, scene_delta);
        let eff_tau = (base_tau / cut_boost).max(0.024);
        let alpha = (1.0 - (-dt_secs / eff_tau).exp()).clamp(0.04, 1.0);

        let cur = match self.smooth_ok {
            None => target_ok,
            Some(prev) => [
                prev[0] + (target_ok[0] - prev[0]) * alpha,
                prev[1] + (target_ok[1] - prev[1]) * alpha,
                prev[2] + (target_ok[2] - prev[2]) * alpha,
            ],
        };
        self.smooth_ok = Some(cur);

        // 8. Float-precision LED output + accurate sRGB preview
        oklab_to_outputs(cur, cfg)
    }

    fn extract_clustered_oklab(
        &mut self,
        background_mode: bool,
        is_full_zone: bool,
        hard_scene_cut: bool,
    ) -> [f32; 3] {
        let n = self.active_ok.len();
        self.assignments.resize(n, 0);

        // Deterministic hybrid seeding:
        // - Keep top-4 previous centroids during steady scenes for zero-flicker cluster stability
        // - Always add farthest-point seeds from current frame so brand-new colors lock immediately
        let mut centroids = [[0.0_f32; 3]; K_CLUSTERS];
        let mut seeded = 0usize;

        if self.has_prev_centroids && !hard_scene_cut {
            let mut order: [usize; K_CLUSTERS] = [0, 1, 2, 3, 4, 5];
            order.sort_by(|&a, &b| {
                self.prev_centroid_w[b]
                    .partial_cmp(&self.prev_centroid_w[a])
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for &idx in order.iter().take(4) {
                if self.prev_centroid_w[idx] > 1e-4 {
                    centroids[seeded] = self.prev_centroids[idx];
                    seeded += 1;
                }
            }
        }

        if seeded == 0 {
            // Seed 0: pick the pixel with highest background weight (most smooth backdrop point)
            let mut best_i = 0usize;
            let mut best_w = -1.0_f32;
            for i in 0..n {
                let w = self.active_bg_w[i] * (0.4 + 0.6 * self.active_smooth[i]);
                if w > best_w {
                    best_w = w;
                    best_i = i;
                }
            }
            centroids[0] = self.active_ok[best_i];
            seeded = 1;
        }

        while seeded < K_CLUSTERS {
            let mut best_i = 0usize;
            let mut best_d = -1.0_f32;
            for i in 0..n {
                let p = self.active_ok[i];
                let mut min_d2 = f32::MAX;
                for c in &centroids[..seeded] {
                    let d2 = oklab_cluster_dist2(p, *c);
                    if d2 < min_d2 {
                        min_d2 = d2;
                    }
                }
                let score = min_d2 * self.active_bg_w[i];
                if score > best_d {
                    best_d = score;
                    best_i = i;
                }
            }
            centroids[seeded] = self.active_ok[best_i];
            seeded += 1;
        }

        // Run K-Means iterations
        let mut sum_w = [0.0_f32; K_CLUSTERS];

        for _ in 0..KMEANS_ITERS {
            let mut sum_l = [0.0_f32; K_CLUSTERS];
            let mut sum_a = [0.0_f32; K_CLUSTERS];
            let mut sum_b = [0.0_f32; K_CLUSTERS];
            sum_w = [0.0; K_CLUSTERS];

            for i in 0..n {
                let p = self.active_ok[i];
                let mut best_k = 0usize;
                let mut best_d2 = oklab_cluster_dist2(p, centroids[0]);
                for k in 1..K_CLUSTERS {
                    let d2 = oklab_cluster_dist2(p, centroids[k]);
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best_k = k;
                    }
                }
                self.assignments[i] = best_k as u8;
                let w = self.active_bg_w[i];
                sum_l[best_k] += p[0] * w;
                sum_a[best_k] += p[1] * w;
                sum_b[best_k] += p[2] * w;
                sum_w[best_k] += w;
            }

            for k in 0..K_CLUSTERS {
                if sum_w[k] > 1e-4 {
                    centroids[k] = [
                        sum_l[k] / sum_w[k],
                        sum_a[k] / sum_w[k],
                        sum_b[k] / sum_w[k],
                    ];
                }
            }
        }

        // Persist centroids for next frame
        self.prev_centroids = centroids;
        self.prev_centroid_w = sum_w;
        self.has_prev_centroids = true;

        // Collect detailed cluster statistics
        let mut count = [0usize; K_CLUSTERS];
        let mut border_count = [0usize; K_CLUSTERS];
        let mut smooth_sum = [0.0_f32; K_CLUSTERS];
        let mut total_border = 0usize;
        let mut total_bg_w = 0.0_f32;

        for k in 0..K_CLUSTERS {
            total_bg_w += sum_w[k];
        }
        if total_bg_w <= 1e-4 {
            return [0.0, 0.0, 0.0];
        }

        for i in 0..n {
            let k = self.assignments[i] as usize;
            count[k] += 1;
            smooth_sum[k] += self.active_smooth[i];
            if self.active_border[i] {
                border_count[k] += 1;
                total_border += 1;
            }
        }

        // Score every cluster
        let mut scores = [0.0_f32; K_CLUSTERS];
        let mut areas = [0.0_f32; K_CLUSTERS];
        let mut best_k = 0usize;
        let mut best_score = -1.0_f32;

        for k in 0..K_CLUSTERS {
            if count[k] == 0 || sum_w[k] <= 1e-4 {
                continue;
            }
            let area = count[k] as f32 / n as f32;
            areas[k] = area;
            let bg_share = sum_w[k] / total_bg_w;
            let border_share = if total_border > 0 {
                border_count[k] as f32 / total_border as f32
            } else {
                bg_share
            };
            let avg_smooth = smooth_sum[k] / count[k] as f32;
            let [cl, ca, cb] = centroids[k];
            let chroma = ca.hypot(cb);

            let mut score = if background_mode {
                // True Background / Full Immersion scoring:
                // Area + spatial smoothness + border framing drive the decision.
                // Small bright icons/HUD (<5% area, low smoothness) cannot hijack the room.
                let area_gate = smoothstep(0.015, 0.09, area);
                let bg_mass = if is_full_zone {
                    (0.62 * bg_share + 0.38 * border_share) * (0.38 + 0.62 * avg_smooth)
                } else {
                    bg_share * (0.45 + 0.55 * avg_smooth)
                };
                let vis_energy = 0.12 + 0.88 * smoothstep(0.14, 0.34, cl + chroma * 1.4);
                let chroma_bonus = 1.0 + (chroma / 0.13).min(1.6) * 1.35;
                let white_damp = if cl > 0.92 && chroma < 0.025 && area < 0.55 {
                    0.65
                } else {
                    1.0
                };
                bg_mass * (0.12 + 0.88 * area_gate) * vis_energy * chroma_bonus * white_damp
            } else {
                // Upgraded Dominant mode: stronger priority for main colorful light source/accent,
                // while still suppressing tiny 1-2% HUD icons & eliminating flicker.
                let area_gate = smoothstep(0.012, 0.065, area);
                let vis_energy = 0.08 + 0.92 * smoothstep(0.13, 0.30, cl + chroma * 1.6);
                let chroma_bonus = 0.42 + (chroma / 0.10).min(2.4) * 2.15;
                bg_share
                    * (0.45 + 0.55 * avg_smooth)
                    * (0.10 + 0.90 * area_gate)
                    * vis_energy
                    * chroma_bonus
            };

            // Temporal winner hysteresis: prevents rapid ping-ponging on split-color scenes
            if !hard_scene_cut {
                if let Some(prev_lock) = self.locked_ok {
                    let d = oklab_dist(centroids[k], prev_lock);
                    if d < 0.14 {
                        score *= 1.0 + 0.22 * (1.0 - d / 0.14);
                    }
                }
            }

            scores[k] = score;
            if score > best_score {
                best_score = score;
                best_k = k;
            }
        }

        if best_score <= 0.0 {
            return [0.0, 0.0, 0.0];
        }

        // Same-hue companion merge: smoothly unifies gradient shades of the SAME background color
        // (e.g., light sky blue + deep ocean blue) while NEVER mixing opposing hues into muddy grey!
        let best_c = centroids[best_k];
        let best_chroma = best_c[1].hypot(best_c[2]);
        let mut tw = scores[best_k];
        let mut tl = best_c[0] * tw;
        let mut ta = best_c[1] * tw;
        let mut tb = best_c[2] * tw;

        for j in 0..K_CLUSTERS {
            if j == best_k || areas[j] < 0.07 || scores[j] < 0.14 * scores[best_k] {
                continue;
            }
            let cj = centroids[j];
            if (cj[0] - best_c[0]).abs() > 0.34 {
                continue;
            }
            let cj_chroma = cj[1].hypot(cj[2]);
            let sim = if best_chroma < 0.032 && cj_chroma < 0.032 {
                0.65
            } else if best_chroma >= 0.025 && cj_chroma >= 0.025 {
                let cos_h = (best_c[1] * cj[1] + best_c[2] * cj[2]) / (best_chroma * cj_chroma);
                if cos_h > 0.72 {
                    (cos_h - 0.72) / 0.28
                } else {
                    0.0
                }
            } else {
                0.0
            };

            if sim > 0.0 {
                let mw = scores[j] * sim;
                tl += cj[0] * mw;
                ta += cj[1] * mw;
                tb += cj[2] * mw;
                tw += mw;
            }
        }

        let chosen = [tl / tw, ta / tw, tb / tw];
        self.locked_ok = Some(chosen);
        chosen
    }

    fn extract_vivid_oklab(&mut self) -> [f32; 3] {
        let mut sl = 0.0_f32;
        let mut sa = 0.0_f32;
        let mut sb = 0.0_f32;
        let mut sw = 0.0_f32;
        for (i, ok) in self.active_ok.iter().enumerate() {
            let chroma = ok[1].hypot(ok[2]);
            let vis = 0.15 + 0.85 * smoothstep(0.12, 0.35, ok[0] + chroma);
            let w = (0.18 + (chroma * 8.0).powi(2).min(6.0)) * vis * (0.4 + 0.6 * self.active_smooth[i]);
            sl += ok[0] * w;
            sa += ok[1] * w;
            sb += ok[2] * w;
            sw += w;
        }
        if sw <= 1e-4 {
            [0.0, 0.0, 0.0]
        } else {
            let c = [sl / sw, sa / sw, sb / sw];
            self.locked_ok = Some(c);
            c
        }
    }

    fn extract_balanced_oklab(&mut self) -> [f32; 3] {
        let mut sl = 0.0_f32;
        let mut sa = 0.0_f32;
        let mut sb = 0.0_f32;
        let mut sw = 0.0_f32;
        for (i, ok) in self.active_ok.iter().enumerate() {
            let chroma = ok[1].hypot(ok[2]);
            let w = (0.7 + chroma * 2.0) * (0.5 + 0.5 * self.active_smooth[i]);
            sl += ok[0] * w;
            sa += ok[1] * w;
            sb += ok[2] * w;
            sw += w;
        }
        if sw <= 1e-4 {
            [0.0, 0.0, 0.0]
        } else {
            let c = [sl / sw, sa / sw, sb / sw];
            self.locked_ok = Some(c);
            c
        }
    }
}

/// Detects uniform near-black letterbox (top/bottom) and pillarbox (left/right) bars.
/// Unlike per-pixel dark rejection, dark pixels INSIDE the picture are completely preserved.
fn detect_active_bounds(bgra: &[u8]) -> (usize, usize, usize, usize) {
    let is_bar_pixel = |x: usize, y: usize| -> bool {
        let idx = (y * GRID_W + x) * 4;
        bgra[idx] <= 16 && bgra[idx + 1] <= 16 && bgra[idx + 2] <= 16
    };

    let row_is_solid_bar = |y: usize| -> bool {
        let mut dark = 0usize;
        let mut sum_peak = 0u32;
        for x in 0..GRID_W {
            let idx = (y * GRID_W + x) * 4;
            let p = bgra[idx].max(bgra[idx + 1]).max(bgra[idx + 2]);
            if p <= 16 {
                dark += 1;
            }
            sum_peak += p as u32;
        }
        dark * 100 >= GRID_W * 93 && sum_peak <= (GRID_W as u32) * 14
    };

    // For bottom letterbox bars that may contain centered subtitles: check outer left & right 25% flanks
    let row_flanks_are_bar = |y: usize| -> bool {
        let flank_w = GRID_W / 4;
        let mut dark = 0usize;
        let total = flank_w * 2;
        for x in 0..flank_w {
            if is_bar_pixel(x, y) {
                dark += 1;
            }
            if is_bar_pixel(GRID_W - 1 - x, y) {
                dark += 1;
            }
        }
        dark * 100 >= total * 92
    };

    let max_bar_y = GRID_H / 3;
    let mut top_y = 0usize;
    while top_y < max_bar_y && row_is_solid_bar(top_y) {
        top_y += 1;
    }

    let mut bot_margin = 0usize;
    while bot_margin < max_bar_y {
        let y = GRID_H - 1 - bot_margin;
        let matched = row_is_solid_bar(y)
            || (top_y >= 2 && bot_margin < top_y + 1 && row_flanks_are_bar(y));
        if matched {
            bot_margin += 1;
        } else {
            break;
        }
    }
    let bot_y = GRID_H.saturating_sub(bot_margin);

    // Pillarbox detection (4:3 video or vertical shorts on 16:9 screen) within active Y range
    let active_y0 = if bot_y > top_y + GRID_H / 3 { top_y } else { 0 };
    let active_y1 = if bot_y > top_y + GRID_H / 3 { bot_y } else { GRID_H };
    let active_h = active_y1 - active_y0;

    let col_is_solid_bar = |x: usize| -> bool {
        let mut dark = 0usize;
        for y in active_y0..active_y1 {
            if is_bar_pixel(x, y) {
                dark += 1;
            }
        }
        dark * 100 >= active_h * 94
    };

    let max_bar_x = GRID_W / 3;
    let mut left_x = 0usize;
    while left_x < max_bar_x && col_is_solid_bar(left_x) {
        left_x += 1;
    }
    let mut right_margin = 0usize;
    while right_margin < max_bar_x && col_is_solid_bar(GRID_W - 1 - right_margin) {
        right_margin += 1;
    }
    let right_x = GRID_W.saturating_sub(right_margin);

    let (fx0, fx1) = if right_x > left_x + GRID_W / 3 {
        (left_x, right_x)
    } else {
        (0, GRID_W)
    };
    let (fy0, fy1) = if bot_y > top_y + GRID_H / 3 {
        (top_y, bot_y)
    } else {
        (0, GRID_H)
    };

    (fx0, fx1, fy0, fy1)
}

/// Converts smoothed Oklab color into both perceptual sRGB preview and gamma+WB LED output.
fn oklab_to_outputs(ok: [f32; 3], cfg: &AmbilightConfig) -> AmbilightSample {
    let l = ok[0].clamp(0.0, 1.0);
    let sat = cfg.saturation_boost.clamp(0.6, 2.5);
    let a = ok[1] * sat;
    let b = ok[2] * sat;

    let [lin_r, lin_g, lin_b] = oklab_to_linear_rgb_gamut_safe([l, a, b]);
    let sr = linear_to_srgb(lin_r);
    let sg = linear_to_srgb(lin_g);
    let sb = linear_to_srgb(lin_b);

    let preview_rgb = (
        (sr * 255.0).round().clamp(0.0, 255.0) as u8,
        (sg * 255.0).round().clamp(0.0, 255.0) as u8,
        (sb * 255.0).round().clamp(0.0, 255.0) as u8,
    );

    // LED gamma correction in full f32 precision (no intermediate u8 quantization drift)
    let gamma = cfg.gamma.clamp(0.5, 2.4);
    let mut led_r = sr.powf(gamma);
    let mut led_g = sg.powf(gamma);
    let mut led_b = sb.powf(gamma);

    // Smooth monotonic dark-scene ambient floor (0% = dims cleanly all the way off on black!)
    let floor = (cfg.min_brightness as f32 / 100.0).clamp(0.0, 0.50);
    if floor > 1e-4 {
        let peak = led_r.max(led_g).max(led_b);
        let target_peak = floor + (1.0 - floor) * peak;
        if peak > 1e-4 {
            let scale = target_peak / peak;
            led_r = (led_r * scale).min(1.0);
            led_g = (led_g * scale).min(1.0);
            led_b = (led_b * scale).min(1.0);
        } else {
            led_r = floor;
            led_g = floor;
            led_b = floor;
        }
    }

    // Physical LED strip white-balance / diode efficiency compensation
    let out_r = (led_r * cfg.wb_r.clamp(0.25, 1.0) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;
    let out_g = (led_g * cfg.wb_g.clamp(0.25, 1.0) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;
    let out_b = (led_b * cfg.wb_b.clamp(0.25, 1.0) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;

    AmbilightSample {
        led_rgb: (out_r, out_g, out_b),
        preview_rgb,
    }
}

#[inline]
fn linear_rgb_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;

    let l_ = l.max(0.0).cbrt();
    let m_ = m.max(0.0).cbrt();
    let s_ = s.max(0.0).cbrt();

    [
        0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
        1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
        0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,
    ]
}

#[inline]
fn oklab_to_linear_rgb(ok: [f32; 3]) -> [f32; 3] {
    let l_ = ok[0] + 0.3963377774 * ok[1] + 0.2158037573 * ok[2];
    let m_ = ok[0] - 0.1055613458 * ok[1] - 0.0638541728 * ok[2];
    let s_ = ok[0] - 0.0894841775 * ok[1] - 1.2914855480 * ok[2];

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
}

/// Hue- and lightness-preserving chroma projection into sRGB linear gamut `[0, 1]^3`.
fn oklab_to_linear_rgb_gamut_safe(ok: [f32; 3]) -> [f32; 3] {
    let l = ok[0].clamp(0.0, 1.0);
    if l <= 1e-5 {
        return [0.0, 0.0, 0.0];
    }
    if l >= 1.0 - 1e-5 {
        return [1.0, 1.0, 1.0];
    }
    let raw = oklab_to_linear_rgb([l, ok[1], ok[2]]);
    if raw[0] >= 0.0
        && raw[0] <= 1.0
        && raw[1] >= 0.0
        && raw[1] <= 1.0
        && raw[2] >= 0.0
        && raw[2] <= 1.0
    {
        return raw;
    }

    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..10 {
        let mid = 0.5 * (lo + hi);
        let c = oklab_to_linear_rgb([l, ok[1] * mid, ok[2] * mid]);
        if c[0] >= 0.0
            && c[0] <= 1.0
            && c[1] >= 0.0
            && c[1] <= 1.0
            && c[2] >= 0.0
            && c[2] <= 1.0
        {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let clipped = oklab_to_linear_rgb([l, ok[1] * lo, ok[2] * lo]);
    [
        clipped[0].clamp(0.0, 1.0),
        clipped[1].clamp(0.0, 1.0),
        clipped[2].clamp(0.0, 1.0),
    ]
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn oklab_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dl = a[0] - b[0];
    let da = a[1] - b[1];
    let db = a[2] - b[2];
    (dl * dl + da * da + db * db).sqrt()
}

#[inline]
fn oklab_cluster_dist2(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dl = a[0] - b[0];
    let da = a[1] - b[1];
    let db = a[2] - b[2];
    dl * dl + 1.35 * (da * da + db * db)
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_frame(fill: (u8, u8, u8)) -> Vec<u8> {
        let mut buf = vec![0u8; GRID_LEN * 4];
        for i in 0..GRID_LEN {
            buf[i * 4] = fill.2; // B
            buf[i * 4 + 1] = fill.1; // G
            buf[i * 4 + 2] = fill.0; // R
            buf[i * 4 + 3] = 255;
        }
        buf
    }

    fn paint_rect(buf: &mut [u8], x0: usize, y0: usize, x1: usize, y1: usize, rgb: (u8, u8, u8)) {
        for y in y0..y1.min(GRID_H) {
            for x in x0..x1.min(GRID_W) {
                let idx = (y * GRID_W + x) * 4;
                buf[idx] = rgb.2;
                buf[idx + 1] = rgb.1;
                buf[idx + 2] = rgb.0;
            }
        }
    }

    fn base_cfg() -> AmbilightConfig {
        AmbilightConfig {
            zone: AmbilightZone::Full,
            algo: AmbilightAlgo::Background,
            ignore_black_bars: true,
            ignore_taskbar: true,
            fps: 20,
            smoothing: 0.25,
            saturation_boost: 1.0,
            gamma: 1.0,
            min_brightness: 0,
            monitor_index: -1,
            wb_r: 1.0,
            wb_g: 1.0,
            wb_b: 1.0,
            wb_apply_all: true,
        }
    }

    #[test]
    fn background_ignores_small_neon_red_hud_on_moody_blue_scene() {
        let mut proc = AmbilightProcessor::new();
        let mut frame = make_frame((25, 68, 125)); // Deep ocean/night blue atmosphere
        // Add a bright neon-red HP bar / YouTube badge (~3.5% of screen)
        paint_rect(&mut frame, 2, 31, 18, 35, (255, 10, 10));
        // Add bright yellow corner icon
        paint_rect(&mut frame, 58, 1, 63, 5, (255, 240, 0));

        let out = proc.process_bgra(&frame, &base_cfg(), 0.05);
        let (r, g, b) = out.preview_rgb;
        assert!(
            b > r + 50 && b > g,
            "Expected moody blue background, got RGB({}, {}, {})",
            r,
            g,
            b
        );
    }

    #[test]
    fn dark_mode_app_with_colorful_video_picks_video_not_grey_chrome() {
        let mut proc = AmbilightProcessor::new();
        let mut frame = make_frame((22, 22, 24)); // Dark-mode YouTube/Spotify chrome
        // Colorful teal/cyan video taking ~40% of screen
        paint_rect(&mut frame, 8, 4, 48, 28, (20, 155, 190));

        let out = proc.process_bgra(&frame, &base_cfg(), 0.05);
        let (r, g, b) = out.preview_rgb;
        assert!(
            b > 130 && g > 110 && r < 70,
            "Expected teal video background, got RGB({}, {}, {})",
            r,
            g,
            b
        );
    }

    #[test]
    fn dark_mode_editor_with_tiny_red_badge_stays_neutral_dark() {
        let mut proc = AmbilightProcessor::new();
        let mut frame = make_frame((28, 30, 34)); // Dark IDE / Discord
        // Tiny 2% red notification icon
        paint_rect(&mut frame, 2, 2, 8, 9, (255, 20, 20));

        let out = proc.process_bgra(&frame, &base_cfg(), 0.05);
        let (r, g, b) = out.preview_rgb;
        assert!(
            (r as i16 - b as i16).abs() < 25 && r < 70,
            "Expected calm dark neutral instead of red badge hijack, got RGB({}, {}, {})",
            r,
            g,
            b
        );
    }

    #[test]
    fn pitch_black_screen_with_small_white_credits_dims_down() {
        let mut proc = AmbilightProcessor::new();
        let mut frame = make_frame((2, 2, 2)); // Pitch black fade
        // Small centered white credits (~3% of screen)
        paint_rect(&mut frame, 26, 28, 38, 33, (245, 245, 245));

        let out = proc.process_bgra(&frame, &base_cfg(), 0.05);
        let (r, g, b) = out.led_rgb;
        assert!(
            r.max(g).max(b) < 20,
            "Expected dark fade to dim down, got LED RGB({}, {}, {})",
            r,
            g,
            b
        );
    }

    #[test]
    fn letterbox_cinema_bars_and_bottom_subtitles_are_cropped_cleanly() {
        let mut proc = AmbilightProcessor::new();
        let mut frame = make_frame((220, 115, 35)); // Warm golden sunset movie
        // Top and bottom 21:9 letterbox black bars (5 rows each)
        paint_rect(&mut frame, 0, 0, GRID_W, 5, (0, 0, 0));
        paint_rect(&mut frame, 0, GRID_H - 5, GRID_W, GRID_H, (0, 0, 0));
        // White subtitles inside bottom black bar
        paint_rect(&mut frame, 20, GRID_H - 4, 44, GRID_H - 1, (255, 255, 255));

        let bounds = detect_active_bounds(&frame);
        assert_eq!(bounds, (0, GRID_W, 5, GRID_H - 5));

        let out = proc.process_bgra(&frame, &base_cfg(), 0.05);
        let (r, g, b) = out.preview_rgb;
        assert!(
            r > 190 && g > 90 && g < 150 && b < 60,
            "Expected warm orange sunset, got RGB({}, {}, {})",
            r,
            g,
            b
        );
    }

    #[test]
    fn white_balance_and_gamma_scale_led_output_without_corrupting_preview() {
        let mut proc = AmbilightProcessor::new();
        let frame = make_frame((255, 255, 255));
        let mut cfg = base_cfg();
        cfg.gamma = 1.8;
        cfg.wb_r = 1.0;
        cfg.wb_g = 0.78;
        cfg.wb_b = 0.65;

        let out = proc.process_bgra(&frame, &cfg, 0.05);
        assert_eq!(out.preview_rgb, (255, 255, 255));
        assert_eq!(out.led_rgb.0, 255);
        assert!((out.led_rgb.1 as i16 - 199).abs() <= 2);
        assert!((out.led_rgb.2 as i16 - 166).abs() <= 2);
    }

    #[test]
    fn scene_cut_transitions_faster_than_tiny_flicker() {
        let mut proc = AmbilightProcessor::new();
        let mut cfg = base_cfg();
        cfg.smoothing = 0.55;

        let blue = make_frame((20, 80, 220));
        let orange = make_frame((240, 110, 20));

        // Settle on blue
        for _ in 0..8 {
            proc.process_bgra(&blue, &cfg, 0.05);
        }
        let after_cut = proc.process_bgra(&orange, &cfg, 0.05);
        assert!(
            after_cut.preview_rgb.0 > 100,
            "Expected fast scene-cut adaptation toward orange, got {:?}",
            after_cut.preview_rgb
        );
    }

    #[test]
    fn sunset_over_dark_mountains_picks_warm_sky_not_black_ground() {
        let mut proc = AmbilightProcessor::new();
        let mut frame = make_frame((235, 130, 40)); // Upper warm sunset sky
        paint_rect(&mut frame, 0, 21, GRID_W, GRID_H, (12, 12, 14)); // Dark mountain silhouette
        paint_rect(&mut frame, 24, 6, 40, 14, (245, 240, 232)); // Bright cloud/sun patch

        let out = proc.process_bgra(&frame, &base_cfg(), 0.05);
        let (r, g, b) = out.preview_rgb;
        assert!(
            r > 190 && g > 90 && g < 165 && b < 70,
            "Expected warm sunset orange sky, got RGB({}, {}, {})",
            r,
            g,
            b
        );
    }

    #[test]
    fn snowy_white_scene_ignores_tiny_saturated_button() {
        let mut proc = AmbilightProcessor::new();
        let mut frame = make_frame((226, 232, 240)); // Soft snowy winter backdrop
        paint_rect(&mut frame, 50, 28, 58, 33, (20, 90, 255)); // Small ~2% vivid blue button

        let out = proc.process_bgra(&frame, &base_cfg(), 0.05);
        let (r, g, b) = out.preview_rgb;
        assert!(
            r > 195 && g > 205 && b > 210,
            "Expected snowy cool-white background, got RGB({}, {}, {})",
            r,
            g,
            b
        );
    }

    #[test]
    fn hysteresis_prevents_flip_flopping_on_nearly_tied_split_screen() {
        let mut proc = AmbilightProcessor::new();
        let cfg = base_cfg();

        // Start with 55% blue left, 45% green right
        let mut frame_a = make_frame((30, 110, 225));
        paint_rect(&mut frame_a, 35, 0, GRID_W, GRID_H, (35, 185, 95));
        for _ in 0..6 {
            proc.process_bgra(&frame_a, &cfg, 0.05);
        }

        // Slightly shift split to 48% blue left, 52% green right — hysteresis should keep blue locked!
        let mut frame_b = make_frame((30, 110, 225));
        paint_rect(&mut frame_b, 31, 0, GRID_W, GRID_H, (35, 185, 95));
        let out = proc.process_bgra(&frame_b, &cfg, 0.05);
        let (r, g, b) = out.preview_rgb;
        assert!(
            b > g,
            "Expected hysteresis to keep blue stable on tiny split shift, got RGB({}, {}, {})",
            r,
            g,
            b
        );
    }
}

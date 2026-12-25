//! Pure native Windows WASAPI Loopback capture with in-place 1024-pt Radix-2 FFT,
//! automatic playback-device switch tracking, adaptive auto-gain (AGC), and Core Audio peak fallback.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

use crate::model::AudioMetrics;

const FFT_N: usize = 1024;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

// KSDATAFORMAT_SUBTYPE_PCM = {00000001-...}, IEEE_FLOAT = {00000003-...}
const SUBTYPE_PCM_DATA1: u32 = 1;
const SUBTYPE_IEEE_FLOAT_DATA1: u32 = 3;

#[derive(Clone, Default)]
pub struct AudioSharedOut {
    pub metrics: AudioMetrics,
    pub device_name: String,
}

pub struct AudioCaptureHandle {
    stop: Arc<AtomicBool>,
    auto_gain: Arc<AtomicBool>,
    out: Arc<Mutex<AudioSharedOut>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl AudioCaptureHandle {
    pub fn start(auto_gain_init: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let auto_gain = Arc::new(AtomicBool::new(auto_gain_init));
        let out = Arc::new(Mutex::new(AudioSharedOut::default()));
        let stop_t = stop.clone();
        let agc_t = auto_gain.clone();
        let out_t = out.clone();
        let join = std::thread::spawn(move || {
            run_audio_thread(stop_t, agc_t, out_t);
        });
        Self {
            stop,
            auto_gain,
            out,
            join: Some(join),
        }
    }

    pub fn set_auto_gain(&self, enabled: bool) {
        self.auto_gain.store(enabled, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> AudioSharedOut {
        self.out.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for AudioCaptureHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn get_default_device_id(enumerator: &IMMDeviceEnumerator) -> Option<(IMMDevice, String)> {
    unsafe {
        let dev = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let id_pwstr = dev.GetId().ok()?;
        let id = id_pwstr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id_pwstr.0 as *const _));
        Some((dev, id))
    }
}

fn run_audio_thread(
    stop: Arc<AtomicBool>,
    auto_gain: Arc<AtomicBool>,
    out: Arc<Mutex<AudioSharedOut>>,
) {
    unsafe {
        let hr_co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let co_ok = hr_co.is_ok();

        let hann: Vec<f32> = (0..FFT_N)
            .map(|i| 0.5 * (1.0 - (TAU * i as f32 / (FFT_N as f32 - 1.0)).cos()))
            .collect();

        while !stop.load(Ordering::Relaxed) {
            let enumerator: IMMDeviceEnumerator =
                match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                    Ok(e) => e,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                };

            let (dev, dev_id) = match get_default_device_id(&enumerator) {
                Some(pair) => pair,
                None => {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };

            if !run_wasapi_loopback(&enumerator, &dev, &dev_id, &hann, &stop, &auto_gain, &out) {
                run_peak_meter_fallback(&enumerator, &dev, &dev_id, &stop, &out);
            }

            if !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
            }
        }

        if co_ok {
            CoUninitialize();
        }
    }
}

unsafe fn run_wasapi_loopback(
    enumerator: &IMMDeviceEnumerator,
    dev: &IMMDevice,
    dev_id: &str,
    hann: &[f32],
    stop: &Arc<AtomicBool>,
    auto_gain: &Arc<AtomicBool>,
    out: &Arc<Mutex<AudioSharedOut>>,
) -> bool {
    let client: IAudioClient = match dev.Activate(CLSCTX_ALL, None) {
        Ok(c) => c,
        Err(_) => return false,
    };

    let mix_ptr: *mut WAVEFORMATEX = match client.GetMixFormat() {
        Ok(p) => p,
        Err(_) => return false,
    };
    if mix_ptr.is_null() {
        return false;
    }

    let fmt = *mix_ptr;
    let channels = (fmt.nChannels as usize).max(1);
    let sample_rate = fmt.nSamplesPerSec.max(8000);
    let bits = fmt.wBitsPerSample;

    let is_float = if fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE && fmt.cbSize >= 22 {
        let ext = *(mix_ptr as *const WAVEFORMATEXTENSIBLE);
        ext.SubFormat.data1 == SUBTYPE_IEEE_FLOAT_DATA1
    } else {
        false
    };
    let is_pcm16 = !is_float
        && bits == 16
        && (fmt.wFormatTag == WAVE_FORMAT_PCM
            || (fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE
                && fmt.cbSize >= 22
                && (*(mix_ptr as *const WAVEFORMATEXTENSIBLE)).SubFormat.data1
                    == SUBTYPE_PCM_DATA1));

    if !is_float && !is_pcm16 {
        CoTaskMemFree(Some(mix_ptr as *const _));
        return false;
    }

    // 50ms buffer duration (in 100ns units)
    let init_res = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK,
        500_000,
        0,
        mix_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_ptr as *const _));
    if init_res.is_err() {
        return false;
    }

    let capture: IAudioCaptureClient = match client.GetService() {
        Ok(c) => c,
        Err(_) => return false,
    };

    if client.Start().is_err() {
        return false;
    }

    let mut ring = [0.0_f32; FFT_N];
    let mut ring_pos = 0usize;
    let mut samples_since_fft = 0usize;
    let mut re = [0.0_f32; FFT_N];
    let mut im = [0.0_f32; FFT_N];

    let bin_hz = sample_rate as f32 / FFT_N as f32;
    let bass_lo = ((25.0 / bin_hz).round() as usize).clamp(1, FFT_N / 2 - 1);
    let bass_hi = ((180.0 / bin_hz).round() as usize).clamp(bass_lo + 1, FFT_N / 2 - 1);
    let mid_hi = ((2000.0 / bin_hz).round() as usize).clamp(bass_hi + 1, FFT_N / 2 - 1);
    let treb_hi = ((12000.0 / bin_hz).round() as usize).clamp(mid_hi + 1, FFT_N / 2);

    let mut agc_env = 0.08_f32;
    let mut bass_avg = 0.05_f32;
    let mut last_dev_check = Instant::now();
    let mut last_audio_ts = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        // Detect if user switched Windows default audio device (e.g., via monomix)
        if last_dev_check.elapsed() >= Duration::from_secs(2) {
            last_dev_check = Instant::now();
            if let Some((_, cur_id)) = get_default_device_id(enumerator) {
                if cur_id != dev_id {
                    let _ = client.Stop();
                    return true; // re-open cleanly on the new default device
                }
            }
        }

        let mut got_packet = false;
        loop {
            let pkt_len = match capture.GetNextPacketSize() {
                Ok(n) => n,
                Err(_) => {
                    let _ = client.Stop();
                    return true;
                }
            };
            if pkt_len == 0 {
                break;
            }
            got_packet = true;

            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            if capture
                .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)
                .is_err()
            {
                let _ = client.Stop();
                return true;
            }

            let silent = (flags & 0x2) != 0; // AUDCLNT_BUFFERFLAGS_SILENT
            let frame_cnt = frames as usize;

            if silent || data_ptr.is_null() {
                for _ in 0..frame_cnt {
                    ring[ring_pos] = 0.0;
                    ring_pos = (ring_pos + 1) % FFT_N;
                }
            } else if is_float {
                let slice = std::slice::from_raw_parts(data_ptr as *const f32, frame_cnt * channels);
                for f in 0..frame_cnt {
                    let mut mono = 0.0_f32;
                    for c in 0..channels {
                        let s = slice[f * channels + c];
                        if s.is_finite() {
                            mono += s;
                        }
                    }
                    ring[ring_pos] = (mono / channels as f32).clamp(-4.0, 4.0);
                    ring_pos = (ring_pos + 1) % FFT_N;
                }
            } else {
                let slice = std::slice::from_raw_parts(data_ptr as *const i16, frame_cnt * channels);
                for f in 0..frame_cnt {
                    let mut mono = 0.0_f32;
                    for c in 0..channels {
                        mono += slice[f * channels + c] as f32 / 32768.0;
                    }
                    ring[ring_pos] = mono / channels as f32;
                    ring_pos = (ring_pos + 1) % FFT_N;
                }
            }

            let _ = capture.ReleaseBuffer(frames);
            samples_since_fft += frame_cnt;

            // Run FFT every ~512 new samples (~10.6ms hop at 48kHz)
            if samples_since_fft >= FFT_N / 2 {
                samples_since_fft = 0;
                last_audio_ts = Instant::now();

                let mut sq_sum = 0.0_f32;
                for i in 0..FFT_N {
                    let s = ring[(ring_pos + i) % FFT_N];
                    sq_sum += s * s;
                    re[i] = s * hann[i];
                    im[i] = 0.0;
                }
                let rms = (sq_sum / FFT_N as f32).max(0.0).sqrt();
                let rms = if rms.is_finite() { rms } else { 0.0 };
                fft_radix2(&mut re, &mut im);

                let norm = FFT_N as f32 * 0.25;
                let mut bass_raw = 0.0_f32;
                for k in bass_lo..bass_hi {
                    let m = (re[k] * re[k] + im[k] * im[k]).max(0.0).sqrt() / norm;
                    if m.is_finite() {
                        bass_raw += m;
                    }
                }
                bass_raw /= (bass_hi - bass_lo).max(1) as f32;

                let mut mid_raw = 0.0_f32;
                for k in bass_hi..mid_hi {
                    let m = (re[k] * re[k] + im[k] * im[k]).max(0.0).sqrt() / norm;
                    if m.is_finite() {
                        mid_raw += m;
                    }
                }
                mid_raw /= (mid_hi - bass_hi).max(1) as f32;

                let mut treb_raw = 0.0_f32;
                for k in mid_hi..treb_hi {
                    let m = (re[k] * re[k] + im[k] * im[k]).max(0.0).sqrt() / norm;
                    if m.is_finite() {
                        treb_raw += m;
                    }
                }
                treb_raw /= (treb_hi - mid_hi).max(1) as f32;

                // Adaptive Auto-Gain envelope (truly bypassed when user disables AGC)
                let gain = if auto_gain.load(Ordering::Relaxed) {
                    if !agc_env.is_finite() {
                        agc_env = 0.08;
                    }
                    agc_env = (agc_env * 0.992).max(rms).max(0.03);
                    (0.32 / agc_env).clamp(0.75, 4.5)
                } else {
                    1.0
                };

                let level = (rms * 3.4 * gain).clamp(0.0, 1.0);
                let bass = (bass_raw * 4.2 * gain).clamp(0.0, 1.0);
                let mid = (mid_raw * 7.0 * gain).clamp(0.0, 1.0);
                let treble = (treb_raw * 13.0 * gain).clamp(0.0, 1.0);

                if !bass_avg.is_finite() {
                    bass_avg = 0.05;
                }
                bass_avg = bass_avg * 0.88 + bass * 0.12;
                let beat = ((bass - bass_avg * 1.18) * 3.8).clamp(0.0, 1.0);

                if let Ok(mut g) = out.lock() {
                    g.metrics = AudioMetrics {
                        level,
                        bass,
                        mid,
                        treble,
                        beat,
                        is_fft: true,
                    };
                    g.device_name = "WASAPI Loopback FFT".to_string();
                }
            }
        }

        if !got_packet {
            // When Windows outputs total silence, WASAPI loopback delivers 0 packets; decay cleanly to 0
            if last_audio_ts.elapsed() > Duration::from_millis(120) {
                if let Ok(mut g) = out.lock() {
                    let decay = |v: f32| {
                        let next = v * 0.82;
                        if next < 1e-4 || !next.is_finite() { 0.0 } else { next }
                    };
                    g.metrics.level = decay(g.metrics.level);
                    g.metrics.bass = decay(g.metrics.bass);
                    g.metrics.mid = decay(g.metrics.mid);
                    g.metrics.treble = decay(g.metrics.treble);
                    g.metrics.beat = 0.0;
                    g.metrics.is_fft = true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let _ = client.Stop();
    true
}

unsafe fn run_peak_meter_fallback(
    enumerator: &IMMDeviceEnumerator,
    dev: &IMMDevice,
    dev_id: &str,
    stop: &Arc<AtomicBool>,
    out: &Arc<Mutex<AudioSharedOut>>,
) {
    let meter: IAudioMeterInformation = match dev.Activate(CLSCTX_ALL, None) {
        Ok(m) => m,
        Err(_) => {
            std::thread::sleep(Duration::from_millis(400));
            return;
        }
    };

    let mut avg = 0.05_f32;
    let mut prev = 0.0_f32;
    let mut last_check = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        if last_check.elapsed() >= Duration::from_secs(2) {
            last_check = Instant::now();
            if let Some((_, cur_id)) = get_default_device_id(enumerator) {
                if cur_id != dev_id {
                    return;
                }
            }
        }
        let peak = meter.GetPeakValue().unwrap_or(0.0).clamp(0.0, 1.0);
        avg = avg * 0.90 + peak * 0.10;
        let delta = (peak - prev).max(0.0);
        prev = peak * 0.65 + prev * 0.35;
        let beat = ((peak - avg * 1.1) * 3.2 + delta * 1.8).clamp(0.0, 1.0);

        if let Ok(mut g) = out.lock() {
            g.metrics = AudioMetrics {
                level: peak,
                bass: (peak * 1.1).clamp(0.0, 1.0),
                mid: (peak * 0.85 + delta * 0.5).clamp(0.0, 1.0),
                treble: (delta * 2.5).clamp(0.0, 1.0),
                beat,
                is_fft: false,
            };
            g.device_name = "Core Audio Meter".to_string();
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// In-place Cooley-Tukey Radix-2 FFT (power-of-two N).
fn fft_radix2(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let ang = -TAU / len as f32;
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();
        let half = len >> 1;
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
            i += len;
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_radix2_zero_and_sine_are_finite_and_peak_at_expected_bin() {
        let mut re = [0.0_f32; 64];
        let mut im = [0.0_f32; 64];
        fft_radix2(&mut re, &mut im);
        assert!(re.iter().all(|v| v.is_finite() && *v == 0.0));

        // Bin 4 cosine wave
        for (i, slot) in re.iter_mut().enumerate() {
            *slot = (TAU * 4.0 * i as f32 / 64.0).cos();
        }
        im.fill(0.0);
        fft_radix2(&mut re, &mut im);
        let mag = |k: usize| (re[k] * re[k] + im[k] * im[k]).sqrt();
        assert!(mag(4) > 30.0);
        assert!(mag(0) < 1e-3);
        assert!(mag(10) < 1e-3);
    }
}

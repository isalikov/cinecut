//! Streaming audio analysis and waveform rendering.
//!
//! Input is interleaved f32 PCM at the source sample rate. Per 50 ms window we keep peak and
//! RMS (dBFS x10 as i16), from which silence ranges and waveforms derive. Integrated loudness
//! follows ITU-R BS.1770-4 (K-weighting, 400 ms blocks with 75% overlap, absolute -70 LUFS
//! and relative -10 LU gates). Peaks are sample peaks, not inter-sample true peaks.

use crate::image::{ACCENT, BG, DIM, Image, PANEL, TEXT, fit_text};
use cinecut_model::time::Time;
use serde::{Deserialize, Serialize};

/// 2: tempo and beats. 3: loudness of every 100 ms block (`blocks`).
pub const AUDIO_ANALYSIS_VERSION: u32 = 3;
const FLOOR_DB10: i16 = -1200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioAnalysis {
    pub version: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub window: Time,
    pub duration: Time,
    /// Per-window sample peak in dBFS x10 (floor -120 dB).
    pub peak_db10: Vec<i16>,
    /// Per-window RMS of the channel mix in dBFS x10 (floor -120 dB).
    pub rms_db10: Vec<i16>,
    pub peak_db: f32,
    /// Integrated loudness (LUFS); `None` when the audio is shorter than one gating block or
    /// entirely below the absolute gate.
    pub lufs: Option<f32>,
    pub clipped_samples: u64,
    pub silence: Vec<(Time, Time)>,
    /// Tempo in BPM, when the audio has a clear pulse (`beats`).
    #[serde(default)]
    pub tempo: Option<f32>,
    /// Beat times (source time), empty without a pulse.
    #[serde(default)]
    pub beats: Vec<Time>,
    /// Mean K-weighted power of every 100 ms, as loudness in LU x100 (BS.1770 before gating),
    /// so the loudness of any range can be measured (`range_lufs`).
    #[serde(default)]
    pub blocks: Vec<i16>,
}

#[derive(Debug, Clone, Copy)]
pub struct AudioParams {
    pub window: Time,
    pub silence_db: f32,
    pub min_silence: Time,
    pub clip_level: f32,
}

impl Default for AudioParams {
    fn default() -> Self {
        AudioParams {
            window: Time::from_millis(50),
            silence_db: -45.0,
            min_silence: Time::from_millis(400),
            clip_level: 0.999,
        }
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// K-weighting pre-filter (high shelf) and RLB high-pass for sample rate `fs`, using the
/// analogue prototype parameters published for BS.1770 so any sample rate is supported.
fn k_weighting(fs: f64) -> (Biquad, Biquad) {
    let pi = std::f64::consts::PI;
    // Stage 1: high shelf.
    let (f0, gain_db, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
    let k = (pi * f0 / fs).tan();
    let vh = 10f64.powf(gain_db / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad {
        b: [
            (vh + vb * k / q + k * k) / a0,
            2.0 * (k * k - vh) / a0,
            (vh - vb * k / q + k * k) / a0,
        ],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    // Stage 2: high pass.
    let (f0, q) = (38.13547087602444, 0.5003270373238773);
    let k = (pi * f0 / fs).tan();
    let a0 = 1.0 + k / q + k * k;
    let hp = Biquad {
        b: [1.0, -2.0, 1.0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    (shelf, hp)
}

fn db10(lin: f64) -> i16 {
    if lin <= 1e-6 {
        return FLOOR_DB10;
    }
    ((20.0 * lin.log10()) * 10.0)
        .round()
        .clamp(FLOOR_DB10 as f64, 200.0) as i16
}

pub struct AudioAnalyzer {
    sr: u32,
    ch: usize,
    params: AudioParams,
    win_frames: u64,
    frames: u64,
    // current window
    w_count: u64,
    w_peak: f32,
    w_sq: f64,
    peaks: Vec<i16>,
    rms: Vec<i16>,
    peak: f32,
    clipped: u64,
    // loudness
    filters: Vec<(Biquad, Biquad)>,
    weights: Vec<f64>,
    sub_frames: u64,
    s_count: u64,
    s_acc: f64,
    sub_powers: Vec<f64>,
    onsets: crate::beats::Onsets,
}

impl AudioAnalyzer {
    pub fn new(sample_rate: u32, channels: u32, params: AudioParams) -> AudioAnalyzer {
        let sr = sample_rate.max(1);
        let ch = channels.clamp(1, 32) as usize;
        let weights = (0..ch)
            .map(|i| match (ch, i) {
                (6, 3) => 0.0,           // LFE is excluded
                (6, 4) | (6, 5) => 1.41, // surrounds
                _ => 1.0,
            })
            .collect();
        AudioAnalyzer {
            sr,
            ch,
            params,
            win_frames: params.window.to_samples(sr).max(1) as u64,
            frames: 0,
            w_count: 0,
            w_peak: 0.0,
            w_sq: 0.0,
            peaks: Vec::new(),
            rms: Vec::new(),
            peak: 0.0,
            clipped: 0,
            filters: vec![k_weighting(sr as f64); ch],
            weights,
            sub_frames: (sr as u64 / 10).max(1),
            s_count: 0,
            s_acc: 0.0,
            sub_powers: Vec::new(),
            onsets: crate::beats::Onsets::new(sr),
        }
    }

    /// Push interleaved samples. A trailing partial frame is ignored.
    pub fn push(&mut self, interleaved: &[f32]) {
        for frame in interleaved.chunks_exact(self.ch) {
            let mut mix = 0.0f64;
            let mut kpow = 0.0f64;
            for (c, &x) in frame.iter().enumerate() {
                let x = if x.is_finite() { x } else { 0.0 };
                let a = x.abs();
                if a > self.w_peak {
                    self.w_peak = a;
                }
                if a >= self.params.clip_level {
                    self.clipped += 1;
                }
                mix += x as f64;
                let (s, h) = &mut self.filters[c];
                let y = h.run(s.run(x as f64));
                kpow += self.weights[c] * y * y;
            }
            mix /= self.ch as f64;
            self.onsets.push(mix);
            self.w_sq += mix * mix;
            self.w_count += 1;
            self.s_acc += kpow;
            self.s_count += 1;
            self.frames += 1;
            if self.w_count == self.win_frames {
                self.flush_window();
            }
            if self.s_count == self.sub_frames {
                self.sub_powers.push(self.s_acc / self.s_count as f64);
                self.s_acc = 0.0;
                self.s_count = 0;
            }
        }
    }

    fn flush_window(&mut self) {
        if self.w_count == 0 {
            return;
        }
        self.peaks.push(db10(self.w_peak as f64));
        self.rms
            .push(db10((self.w_sq / self.w_count as f64).sqrt()));
        self.peak = self.peak.max(self.w_peak);
        self.w_count = 0;
        self.w_peak = 0.0;
        self.w_sq = 0.0;
    }

    pub fn finish(mut self) -> AudioAnalysis {
        self.flush_window();
        let lufs = integrated_loudness(&self.sub_powers);
        let duration = Time::from_samples(self.frames as i64, self.sr);
        let win = self.params.window;
        let mut silence = Vec::new();
        let mut start: Option<usize> = None;
        let thresh = (self.params.silence_db * 10.0) as i16;
        for i in 0..=self.rms.len() {
            let quiet = i < self.rms.len() && self.rms[i] < thresh;
            match (quiet, start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    let a = Time(win.0 * s as i64);
                    let b = Time(win.0 * i as i64).min(duration);
                    if b.saturating_sub(a) >= self.params.min_silence {
                        silence.push((a, b));
                    }
                    start = None;
                }
                _ => {}
            }
        }
        let (tempo, beats) = match crate::beats::track(&self.onsets.envelope) {
            Some((t, b)) => (Some(t), b),
            None => (None, Vec::new()),
        };
        let blocks = self
            .sub_powers
            .iter()
            .map(|&p| {
                ((-0.691 + 10.0 * p.max(1e-12).log10()) * 100.0).clamp(-12000.0, 3000.0) as i16
            })
            .collect();
        AudioAnalysis {
            tempo,
            beats,
            blocks,
            version: AUDIO_ANALYSIS_VERSION,
            sample_rate: self.sr,
            channels: self.ch as u32,
            window: win,
            duration,
            peak_db10: self.peaks,
            rms_db10: self.rms,
            peak_db: if self.peak > 1e-6 {
                20.0 * self.peak.log10()
            } else {
                -120.0
            },
            lufs,
            clipped_samples: self.clipped,
            silence,
        }
    }
}

fn integrated_loudness(sub: &[f64]) -> Option<f32> {
    if sub.len() < 4 {
        return None;
    }
    let blocks: Vec<f64> = sub
        .windows(4)
        .map(|w| w.iter().sum::<f64>() / 4.0)
        .collect();
    let lk = |p: f64| -0.691 + 10.0 * p.max(1e-12).log10();
    let abs: Vec<f64> = blocks.iter().copied().filter(|&p| lk(p) > -70.0).collect();
    if abs.is_empty() {
        return None;
    }
    let rel_gate = lk(abs.iter().sum::<f64>() / abs.len() as f64) - 10.0;
    let rel: Vec<f64> = abs.iter().copied().filter(|&p| lk(p) > rel_gate).collect();
    if rel.is_empty() {
        return None;
    }
    Some(lk(rel.iter().sum::<f64>() / rel.len() as f64) as f32)
}

impl AudioAnalysis {
    /// Integrated loudness (LUFS, BS.1770 gating) of source time `[from, to)`, from the 100 ms
    /// blocks; `None` when the range is shorter than one 400 ms gating block or silent.
    pub fn range_lufs(&self, from: Time, to: Time) -> Option<f32> {
        let block = Time(crate::FLICKS_PER_BLOCK);
        let a = (from.0.max(0) / block.0) as usize;
        let b = ((to.0.max(0) + block.0 - 1) / block.0) as usize;
        let b = b.min(self.blocks.len());
        if b <= a {
            return None;
        }
        let powers: Vec<f64> = self.blocks[a..b]
            .iter()
            .map(|&lu| 10f64.powf((lu as f64 / 100.0 + 0.691) / 10.0))
            .collect();
        integrated_loudness(&powers)
    }

    fn window_range(&self, from: Time, to: Time) -> (usize, usize) {
        let w = self.window.0.max(1);
        let a = (from.0.max(0) / w) as usize;
        let b = ((to.0.max(0) + w - 1) / w) as usize;
        (a.min(self.rms_db10.len()), b.min(self.rms_db10.len()))
    }

    /// Peak dBFS, mean RMS dBFS and clipped windows within `[from, to)`.
    pub fn range_levels(&self, from: Time, to: Time) -> (f32, f32, usize) {
        let (a, b) = self.window_range(from, to);
        if b <= a {
            return (-120.0, -120.0, 0);
        }
        let peak = self.peak_db10[a..b]
            .iter()
            .copied()
            .max()
            .unwrap_or(FLOOR_DB10) as f32
            / 10.0;
        let mean_pow: f64 = self.rms_db10[a..b]
            .iter()
            .map(|&d| 10f64.powf(d as f64 / 100.0))
            .sum::<f64>()
            / (b - a) as f64;
        let rms = (10.0 * mean_pow.max(1e-12).log10()) as f32;
        let clipped = self.peak_db10[a..b].iter().filter(|&&d| d >= -1).count();
        (peak, rms, clipped)
    }

    /// Silence ranges overlapping `[from, to)`, clipped to it.
    pub fn silence_in(&self, from: Time, to: Time) -> Vec<(Time, Time)> {
        self.silence
            .iter()
            .filter(|(a, b)| *b > from && *a < to)
            .map(|(a, b)| ((*a).max(from), (*b).min(to)))
            .collect()
    }
}

fn tick_step(span: Time, max_ticks: i64) -> Time {
    let steps_ms = [
        100, 200, 500, 1000, 2000, 5000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000,
        1_800_000, 3_600_000,
    ];
    for ms in steps_ms {
        let t = Time::from_millis(ms);
        if span.0 / t.0.max(1) <= max_ticks {
            return t;
        }
    }
    Time::from_secs(3600)
}

/// Render a dB-scaled waveform of `[from, to)` with silence shading, clip markers and a time
/// axis. `title` goes in the header.
pub fn waveform(
    a: &AudioAnalysis,
    from: Time,
    to: Time,
    width: u32,
    height: u32,
    title: &str,
) -> Image {
    let width = width.clamp(320, 2048);
    let height = height.clamp(120, 1024);
    let header = 26u32;
    let axis = 18u32;
    let plot_h = height - header - axis;
    let mut img = Image::new(width, height, BG);
    let (pk, rm, clips) = a.range_levels(from, to);
    let lufs = a
        .lufs
        .map(|l| format!("{l:.1} LUFS (file)"))
        .unwrap_or_else(|| "LUFS n/a".into());
    let head = format!(
        "{title} | peak {pk:.1} dBFS | rms {rm:.1} dBFS | {lufs}{}",
        if clips > 0 {
            format!(" | {clips} CLIPPED")
        } else {
            String::new()
        }
    );
    img.text(6, 6, &fit_text(&head, 2, width - 12), 2, TEXT);
    let top = header as i64;
    img.fill_rect(0, top, width as i64, plot_h as i64, PANEL);
    let span = to.saturating_sub(from).max(Time(1));
    let col_time = |x: u32| Time(from.0 + (span.0 as i128 * x as i128 / width as i128) as i64);
    for (s, e) in a.silence_in(from, to) {
        let x0 = ((s.0 - from.0) as i128 * width as i128 / span.0 as i128) as i64;
        let x1 = ((e.0 - from.0) as i128 * width as i128 / span.0 as i128) as i64;
        img.tint_rect(x0, top, (x1 - x0).max(1), plot_h as i64, [60, 90, 160], 90);
    }
    let mid = top + plot_h as i64 / 2;
    let half = plot_h as f32 / 2.0 - 2.0;
    let level =
        |db10: i16| -> i64 { (((db10 as f32 / 10.0 + 60.0) / 60.0).clamp(0.0, 1.0) * half) as i64 };
    for x in 0..width {
        let (wa, wb) = a.window_range(col_time(x), col_time(x + 1));
        let wb = wb.max(wa + 1).min(a.rms_db10.len());
        if wa >= wb {
            continue;
        }
        let p = a.peak_db10[wa..wb]
            .iter()
            .copied()
            .max()
            .unwrap_or(FLOOR_DB10);
        let r = a.rms_db10[wa..wb]
            .iter()
            .copied()
            .max()
            .unwrap_or(FLOOR_DB10);
        let hp = level(p);
        let hr = level(r);
        img.vline(x as i64, mid - hp, mid + hp, [110, 160, 120]);
        img.vline(x as i64, mid - hr, mid + hr, [150, 230, 160]);
        if p >= -1 {
            img.fill_rect(x as i64, top, 1, 4, [240, 60, 60]);
        }
    }
    img.hline(0, width as i64 - 1, mid, DIM);
    // -6 / -20 dB guides
    for g in [-60i16, -200] {
        let h = level(g);
        img.hline(0, width as i64 - 1, mid - h, [70, 70, 80]);
        img.hline(0, width as i64 - 1, mid + h, [70, 70, 80]);
    }
    let base = (header + plot_h) as i64;
    let step = tick_step(span, (width / 110).max(2) as i64);
    let mut t = Time((from.0 + step.0 - 1).div_euclid(step.0) * step.0);
    while t < to {
        let x = ((t.0 - from.0) as i128 * width as i128 / span.0 as i128) as i64;
        img.vline(x, base, base + 4, TEXT);
        img.text(x + 2, base + 6, &t.clock_short(), 1, ACCENT);
        t = t.saturating_add(step);
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(sr: u32, ch: usize, secs: f64, freq: f64, amp: f32) -> Vec<f32> {
        let n = (sr as f64 * secs) as usize;
        let mut v = Vec::with_capacity(n * ch);
        for i in 0..n {
            let s = amp * (2.0 * std::f64::consts::PI * freq * i as f64 / sr as f64).sin() as f32;
            for _ in 0..ch {
                v.push(s);
            }
        }
        v
    }

    #[test]
    fn loudness_of_reference_tone() {
        // BS.1770 calibration: a full-scale 1 kHz sine in one channel reads -3.01 LKFS (the
        // -0.691 offset cancels the K-filter gain at 1 kHz). Amplitude 0.1 in both channels:
        // -0.691 + 10*log10(2 * 0.005) + 0.691 = -20.0 LUFS.
        let mut a = AudioAnalyzer::new(48_000, 2, AudioParams::default());
        a.push(&sine(48_000, 2, 5.0, 1000.0, 0.1));
        let r = a.finish();
        let l = r.lufs.unwrap();
        assert!((l - (-20.0)).abs() < 0.1, "lufs={l}");
        // The same tone at 44.1 kHz (coefficients are derived per rate) agrees.
        let mut b = AudioAnalyzer::new(44_100, 1, AudioParams::default());
        b.push(&sine(44_100, 1, 5.0, 1000.0, 1.0));
        let lb = b.finish().lufs.unwrap();
        assert!((lb - (-3.01)).abs() < 0.1, "mono full scale lufs={lb}");
        assert!((r.peak_db - (-20.0)).abs() < 0.05, "{}", r.peak_db);
        assert_eq!(r.clipped_samples, 0);
        assert!(r.silence.is_empty());
        assert_eq!(r.duration, Time::from_secs(5));
    }

    #[test]
    fn silence_and_clipping() {
        let sr = 16_000;
        let mut pcm = sine(sr, 1, 1.0, 440.0, 0.5);
        pcm.extend(vec![0.0; sr as usize]); // 1 s silence
        pcm.extend(sine(sr, 1, 1.0, 440.0, 1.2)); // clipped (values above 1.0)
        let mut a = AudioAnalyzer::new(sr, 1, AudioParams::default());
        a.push(&pcm);
        let r = a.finish();
        assert_eq!(r.silence, vec![(Time::from_secs(1), Time::from_secs(2))]);
        assert!(r.clipped_samples > 1000);
        let (_, _, clipped_windows) = r.range_levels(Time::from_secs(2), Time::from_secs(3));
        assert!(clipped_windows > 0);
        let (pk, _, c0) = r.range_levels(Time::ZERO, Time::from_secs(1));
        assert!((pk - (-6.0)).abs() < 0.2 && c0 == 0, "{pk}");
        assert_eq!(
            r.silence_in(Time::from_millis(1500), Time::from_secs(3)),
            vec![(Time::from_millis(1500), Time::from_secs(2))]
        );
    }

    #[test]
    fn waveform_renders() {
        let mut a = AudioAnalyzer::new(8_000, 1, AudioParams::default());
        a.push(&sine(8_000, 1, 3.0, 300.0, 0.3));
        let r = a.finish();
        let img = waveform(&r, Time::ZERO, Time::from_secs(3), 600, 200, "a.wav");
        assert_eq!((img.w, img.h), (600, 200));
        // Bright RMS pixels exist in the middle row region.
        let mid = 26 + (200 - 26 - 18) / 2;
        assert_eq!(img.get(300, mid as u32 - 5), [150, 230, 160]);
    }
}

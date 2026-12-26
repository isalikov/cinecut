//! Beat tracking for music: an onset-strength envelope (rises of energy in three bands,
//! 100 per second), the tempo from its autocorrelation (60..200 BPM, weighted towards 120 BPM
//! against octave errors), the phase that lines a beat grid up with the onsets, and each beat
//! moved to the strongest onset near its grid point. Audio without a clear periodic pulse
//! (speech, a steady tone) gets no tempo and no beats.

use cinecut_model::time::Time;

/// Onset envelope frames per second.
pub const ONSET_RATE: u32 = 100;
const MIN_BPM: f64 = 60.0;
const MAX_BPM: f64 = 200.0;
/// The autocorrelation peak must stand this far above the mean of the searched lags.
const MIN_PEAK_RATIO: f64 = 1.6;
/// Onsets weaker than this (a rise of log band energy) are not a pulse: a steady tone's
/// energy wobbles from frame to frame by far less.
const MIN_ONSET: f64 = 0.5;

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    /// RBJ cookbook low or high pass at `f0` Hz, Q 0.707.
    fn new(fs: f64, f0: f64, high: bool) -> Biquad {
        let w = 2.0 * std::f64::consts::PI * f0 / fs;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        let (b0, b1) = if high {
            ((1.0 + cos) / 2.0, -(1.0 + cos))
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos)
        };
        Biquad {
            b: [b0 / a0, b1 / a0, b0 / a0],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }

    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Streams mono samples into the onset envelope.
pub struct Onsets {
    hop: usize,
    count: usize,
    low: Biquad,
    mid: (Biquad, Biquad),
    high: Biquad,
    acc: [f64; 3],
    prev: Option<[f64; 3]>,
    pub envelope: Vec<f32>,
}

impl Onsets {
    pub fn new(sample_rate: u32) -> Onsets {
        let fs = sample_rate.max(1000) as f64;
        Onsets {
            hop: (sample_rate / ONSET_RATE).max(1) as usize,
            count: 0,
            low: Biquad::new(fs, 150.0, false),
            mid: (Biquad::new(fs, 150.0, true), Biquad::new(fs, 2000.0, false)),
            high: Biquad::new(fs, 2000.0, true),
            acc: [0.0; 3],
            prev: None,
            envelope: Vec::new(),
        }
    }

    #[inline]
    pub fn push(&mut self, x: f64) {
        let l = self.low.run(x);
        let m = self.mid.1.run(self.mid.0.run(x));
        let h = self.high.run(x);
        self.acc[0] += l * l;
        self.acc[1] += m * m;
        self.acc[2] += h * h;
        self.count += 1;
        if self.count == self.hop {
            let n = self.count as f64;
            let now = self.acc.map(|e| (1.0 + 1e4 * e / n).ln());
            let rise: f64 = match self.prev {
                Some(p) => now.iter().zip(p).map(|(a, b)| (a - b).max(0.0)).sum(),
                None => 0.0,
            };
            self.envelope.push(rise as f32);
            self.prev = Some(now);
            self.acc = [0.0; 3];
            self.count = 0;
        }
    }
}

/// Tempo (BPM) and beat times from an onset envelope at `ONSET_RATE`, or `None` without a
/// clear pulse.
pub fn track(envelope: &[f32]) -> Option<(f32, Vec<Time>)> {
    let rate = ONSET_RATE as f64;
    let n = envelope.len();
    if n < (rate * 4.0) as usize {
        return None;
    }
    // Detrend: subtract the local mean (half a second around), keep what stands out.
    let half = (rate / 4.0) as usize;
    let mut prefix = vec![0.0f64; n + 1];
    for (i, &v) in envelope.iter().enumerate() {
        prefix[i + 1] = prefix[i] + v as f64;
    }
    let o: Vec<f64> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(n));
            (envelope[i] as f64 - (prefix[b] - prefix[a]) / (b - a) as f64).max(0.0)
        })
        .collect();
    if o.iter().copied().fold(0.0, f64::max) < MIN_ONSET {
        return None;
    }
    let (lo, hi) = (
        (rate * 60.0 / MAX_BPM).floor() as usize,
        (rate * 60.0 / MIN_BPM).ceil() as usize,
    );
    if hi + 1 >= n {
        return None;
    }
    let ac = |lag: usize| -> f64 {
        (0..n - lag).map(|i| o[i] * o[i + lag]).sum::<f64>() / (n - lag) as f64
    };
    let raw: Vec<(usize, f64)> = (lo..=hi).map(|l| (l, ac(l))).collect();
    let mean = raw.iter().map(|x| x.1).sum::<f64>() / raw.len() as f64;
    if mean <= 0.0 {
        return None;
    }
    let prior = |lag: f64| {
        let bpm = rate * 60.0 / lag;
        (-0.5 * ((bpm / 120.0).log2() / 1.0).powi(2)).exp()
    };
    let (best, peak) = raw
        .iter()
        .copied()
        .max_by(|a, b| (a.1 * prior(a.0 as f64)).total_cmp(&(b.1 * prior(b.0 as f64))))?;
    if peak < MIN_PEAK_RATIO * mean {
        return None;
    }
    // Sub-frame period from a parabola through the peak and its neighbours.
    let at = |l: usize| raw.iter().find(|x| x.0 == l).map(|x| x.1);
    let period = match (at(best - 1), at(best + 1)) {
        (Some(a), Some(c)) if a + c - 2.0 * peak < 0.0 => {
            best as f64 + 0.5 * (a - c) / (a - 2.0 * peak + c)
        }
        _ => best as f64,
    };
    // Phase: the grid offset collecting the most onset.
    let sample = |t: f64| -> f64 {
        let i = t.floor() as usize;
        if i + 1 >= n {
            return 0.0;
        }
        let f = t - i as f64;
        o[i] * (1.0 - f) + o[i + 1] * f
    };
    let steps = (period * 4.0).ceil() as usize;
    let phase = (0..steps)
        .map(|k| k as f64 * period / steps as f64)
        .max_by(|&a, &b| {
            let score = |p: f64| {
                let mut s = 0.0;
                let mut t = p;
                while t < n as f64 {
                    s += sample(t);
                    t += period;
                }
                s
            };
            score(a).total_cmp(&score(b))
        })?;
    // Each beat moves to the strongest onset within a tenth of a period of its grid point.
    let reach = (period / 10.0).max(1.0) as usize;
    let mut beats = Vec::new();
    let mut t = phase;
    while t < n as f64 {
        let c = t.round() as usize;
        let (a, b) = (c.saturating_sub(reach), (c + reach + 1).min(n));
        let i = (a..b)
            .max_by(|&x, &y| o[x].total_cmp(&o[y]))
            .unwrap_or(c.min(n - 1));
        let at = if o[i] > 0.0 { i } else { c.min(n - 1) };
        beats.push(Time::from_millis((at as f64 * 1000.0 / rate).round() as i64));
        t += period;
    }
    beats.dedup();
    Some(((rate * 60.0 / period) as f32, beats))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clicks (2 kHz, 15 ms) every `60/bpm` s from `start`, over `secs` s, plus a quiet tone.
    fn clicks(bpm: f64, start: f64, secs: f64) -> Vec<f32> {
        let sr = 48_000.0;
        (0..(secs * sr) as usize)
            .map(|i| {
                let t = i as f64 / sr;
                let since = (t - start).rem_euclid(60.0 / bpm);
                let click = if t >= start && since < 0.015 {
                    0.8 * (2.0 * std::f64::consts::PI * 2000.0 * t).sin()
                } else {
                    0.0
                };
                (click + 0.05 * (2.0 * std::f64::consts::PI * 220.0 * t).sin()) as f32
            })
            .collect()
    }

    fn analyze(samples: &[f32]) -> Option<(f32, Vec<Time>)> {
        let mut o = Onsets::new(48_000);
        for &x in samples {
            o.push(x as f64);
        }
        track(&o.envelope)
    }

    #[test]
    fn click_tracks_give_their_tempo_and_beats() {
        for (bpm, start) in [(120.0, 0.25), (90.0, 0.1), (150.0, 0.0)] {
            let (tempo, beats) = analyze(&clicks(bpm, start, 12.0)).unwrap();
            assert!((tempo as f64 - bpm).abs() < 1.5, "{bpm}: tempo {tempo}");
            let period = 60.0 / bpm;
            for b in &beats {
                let t = b.as_secs_f64();
                let k = ((t - start) / period).round();
                assert!(
                    (t - (start + k * period)).abs() <= 0.02,
                    "{bpm}: beat at {t}"
                );
            }
            let expected = ((12.0 - start) / period).ceil() as usize;
            assert!(
                beats.len().abs_diff(expected) <= 1,
                "{bpm}: {} beats, want {expected}",
                beats.len()
            );
        }
        // A steady tone has no pulse.
        let tone: Vec<f32> = (0..48_000 * 8)
            .map(|i| {
                (0.3 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()) as f32
            })
            .collect();
        assert!(analyze(&tone).is_none());
    }
}

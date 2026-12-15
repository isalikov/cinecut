//! Streaming structural video analysis over small grayscale frames.
//!
//! The media backend decodes every frame at a tiny size (64x36 luma) and pushes it here with
//! its presentation time. Per frame we keep only a few statistics, so memory is O(frames)
//! bytes-scale and independent of resolution. From those we derive:
//! - hard cuts (adaptive frame-difference + histogram-change detector),
//! - black ranges (dark and flat frames),
//! - frozen ranges (near-identical consecutive frames, excluding black),
//! - per-shot motion (mean absolute frame difference) and exposure (mean luma).
//!
//! Gradual transitions (dissolves, fades) are not detected as cuts in v0.1.

use cinecut_core::time::Time;
use serde::{Deserialize, Serialize};

pub const ANALYSIS_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameStat {
    pub pts: Time,
    /// Mean luma 0..255.
    pub luma: f32,
    /// Luma standard deviation.
    pub std: f32,
    /// Mean absolute difference to the previous frame (0 for the first).
    pub mad: f32,
    /// L1 distance between 16-bin luma histograms of this and the previous frame (0..2).
    pub hist: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shot {
    /// 1-based shot number.
    pub n: u32,
    pub start: Time,
    pub end: Time,
    /// Representative frame time (the steadiest frame near the middle).
    pub rep: Time,
    /// Mean absolute frame difference inside the shot (0..255); higher means more motion.
    pub motion: f32,
    /// Mean luma inside the shot (0..255).
    pub luma: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoAnalysis {
    pub version: u32,
    pub frames: u64,
    pub duration: Time,
    pub shots: Vec<Shot>,
    pub black: Vec<(Time, Time)>,
    pub frozen: Vec<(Time, Time)>,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoParams {
    /// Shortest allowed shot; closer cuts are merged (suppresses flashes).
    pub min_shot: Time,
    pub black_luma: f32,
    pub black_std: f32,
    pub min_black: Time,
    pub freeze_mad: f32,
    pub min_freeze: Time,
}

impl Default for VideoParams {
    fn default() -> Self {
        VideoParams {
            min_shot: Time::from_millis(400),
            black_luma: 24.0,
            black_std: 10.0,
            min_black: Time::from_millis(100),
            freeze_mad: 0.4,
            min_freeze: Time::from_millis(1000),
        }
    }
}

pub struct VideoAnalyzer {
    w: usize,
    h: usize,
    prev: Option<Vec<u8>>,
    prev_hist: [u32; 16],
    stats: Vec<FrameStat>,
}

impl VideoAnalyzer {
    pub fn new(w: usize, h: usize) -> VideoAnalyzer {
        VideoAnalyzer {
            w,
            h,
            prev: None,
            prev_hist: [0; 16],
            stats: Vec::new(),
        }
    }

    pub fn frame_len(&self) -> usize {
        self.w * self.h
    }

    pub fn push(&mut self, pts: Time, gray: &[u8]) {
        let n = self.frame_len().min(gray.len()).max(1);
        let px = &gray[..n.min(gray.len())];
        let mut hist = [0u32; 16];
        let mut sum = 0u64;
        let mut sq = 0u64;
        for &p in px {
            hist[(p >> 4) as usize] += 1;
            sum += p as u64;
            sq += (p as u64) * (p as u64);
        }
        let mean = sum as f64 / n as f64;
        let var = (sq as f64 / n as f64 - mean * mean).max(0.0);
        let (mad, hd) = match &self.prev {
            Some(prev) => {
                let d: u64 = px
                    .iter()
                    .zip(prev.iter())
                    .map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs() as u64)
                    .sum();
                let hd: u32 = hist
                    .iter()
                    .zip(self.prev_hist.iter())
                    .map(|(a, b)| a.abs_diff(*b))
                    .sum();
                (d as f32 / n as f32, hd as f32 / n as f32)
            }
            None => (0.0, 0.0),
        };
        self.stats.push(FrameStat {
            pts,
            luma: mean as f32,
            std: var.sqrt() as f32,
            mad,
            hist: hd,
        });
        self.prev = Some(px.to_vec());
        self.prev_hist = hist;
    }

    /// Replace frame times with measured presentation times (one per pushed frame).
    /// Returns false (and leaves times unchanged) when the counts differ.
    pub fn retime(&mut self, pts: &[Time]) -> bool {
        if pts.len() != self.stats.len() {
            return false;
        }
        for (s, t) in self.stats.iter_mut().zip(pts) {
            s.pts = *t;
        }
        true
    }

    /// Assign uniform frame times at `rate` (fallback when per-frame times are unavailable).
    pub fn retime_uniform(&mut self, rate: cinecut_core::Rate) {
        for (i, s) in self.stats.iter_mut().enumerate() {
            s.pts = rate.frames_to_time(i as i64);
        }
    }

    pub fn len(&self) -> usize {
        self.stats.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stats.is_empty()
    }

    pub fn stats(&self) -> &[FrameStat] {
        &self.stats
    }

    pub fn finish(self, duration: Time, params: &VideoParams) -> VideoAnalysis {
        analyze(&self.stats, duration, params)
    }
}

fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Indices of frames that start a new shot (hard cuts).
pub fn detect_cuts(stats: &[FrameStat], params: &VideoParams) -> Vec<usize> {
    let mut cuts: Vec<usize> = Vec::new();
    let mut window = Vec::with_capacity(32);
    for i in 1..stats.len() {
        let s = stats[i];
        window.clear();
        let lo = i.saturating_sub(15);
        let hi = (i + 16).min(stats.len());
        for (j, st) in stats.iter().enumerate().take(hi).skip(lo.max(1)) {
            if j != i {
                window.push(st.mad);
            }
        }
        let local = median(&mut window);
        let strong_change = s.mad >= 20.0 && s.mad >= 3.0 * local + 8.0 && s.hist >= 0.15;
        let histogram_jump = s.hist >= 0.8 && s.mad >= 8.0;
        if strong_change || histogram_jump {
            if let Some(&last) = cuts.last() {
                let gap = s.pts.saturating_sub(stats[last].pts);
                if gap < params.min_shot {
                    // Keep the stronger of two cuts that are too close together.
                    if s.mad > stats[last].mad {
                        cuts.pop();
                        cuts.push(i);
                    }
                    continue;
                }
            } else if s.pts.saturating_sub(stats[0].pts) < params.min_shot {
                continue;
            }
            cuts.push(i);
        }
    }
    cuts
}

fn runs(
    stats: &[FrameStat],
    end: Time,
    min: Time,
    pred: impl Fn(&FrameStat) -> bool,
) -> Vec<(Time, Time)> {
    let mut out = Vec::new();
    let mut start: Option<Time> = None;
    for (i, s) in stats.iter().enumerate() {
        if pred(s) {
            if start.is_none() {
                start = Some(s.pts);
            }
        } else if let Some(st) = start.take() {
            if s.pts.saturating_sub(st) >= min {
                out.push((st, s.pts));
            }
        }
        if i + 1 == stats.len() {
            if let Some(st) = start.take() {
                if end.saturating_sub(st) >= min {
                    out.push((st, end));
                }
            }
        }
    }
    out
}

pub fn analyze(stats: &[FrameStat], duration: Time, params: &VideoParams) -> VideoAnalysis {
    let end = duration.max(stats.last().map(|s| s.pts).unwrap_or(Time::ZERO));
    let cuts = detect_cuts(stats, params);
    let mut bounds = vec![0usize];
    bounds.extend(cuts.iter().copied());
    let mut shots = Vec::new();
    for (k, &b) in bounds.iter().enumerate() {
        if stats.is_empty() {
            break;
        }
        let e = bounds.get(k + 1).copied().unwrap_or(stats.len());
        let start = if k == 0 { Time::ZERO } else { stats[b].pts };
        let stop = if e < stats.len() { stats[e].pts } else { end };
        let inner = &stats[b..e];
        let n = inner.len().max(1) as f32;
        let motion = inner.iter().skip(1).map(|s| s.mad).sum::<f32>()
            / (inner.len().saturating_sub(1)).max(1) as f32;
        let luma = inner.iter().map(|s| s.luma).sum::<f32>() / n;
        // Steadiest frame in the middle half of the shot.
        let q0 = inner.len() / 4;
        let q1 = (inner.len() * 3 / 4).max(q0 + 1).min(inner.len());
        let rep = inner[q0..q1]
            .iter()
            .min_by(|a, b| a.mad.total_cmp(&b.mad))
            .map(|s| s.pts)
            .unwrap_or(start);
        shots.push(Shot {
            n: k as u32 + 1,
            start,
            end: stop,
            rep,
            motion,
            luma,
        });
    }
    let is_black = |s: &FrameStat| s.luma <= params.black_luma && s.std <= params.black_std;
    let black = runs(stats, end, params.min_black, is_black);
    // A frame "repeats" when it equals its predecessor; a frozen range starts at the first
    // frame of the repeated picture, i.e. one frame before the first repeat.
    let mut frozen = runs(&stats[1.min(stats.len())..], end, Time::ZERO, |s| {
        s.mad <= params.freeze_mad && !is_black(s)
    });
    for r in frozen.iter_mut() {
        if let Some(i) = stats.iter().position(|s| s.pts == r.0) {
            if i > 0 {
                r.0 = stats[i - 1].pts;
            }
        }
    }
    frozen.retain(|(a, b)| b.saturating_sub(*a) >= params.min_freeze);
    VideoAnalysis {
        version: ANALYSIS_VERSION,
        frames: stats.len() as u64,
        duration: end,
        shots,
        black,
        frozen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 64;
    const H: usize = 36;

    fn frame(seed: u32, level: u8, noise: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(W * H);
        let mut s = seed.wrapping_mul(2_654_435_761).max(1);
        for i in 0..W * H {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let n = if noise == 0 {
                0
            } else {
                (s % noise as u32) as u8
            };
            // A horizontal gradient so frames have texture.
            let g = ((i % W) * 2) as u8;
            v.push(level.saturating_add(g / 2).saturating_add(n));
        }
        v
    }

    #[test]
    fn finds_cuts_black_and_freeze() {
        let fps = cinecut_core::Rate::fps(30);
        let mut a = VideoAnalyzer::new(W, H);
        let mut k = 0i64;
        // shot 1: 2 s of noisy mid-grey (motion), shot 2: 1 s black, shot 3: 2 s frozen bright frame.
        for i in 0..60 {
            a.push(fps.frames_to_time(k), &frame(i, 90, 12));
            k += 1;
        }
        for _ in 0..30 {
            a.push(fps.frames_to_time(k), &vec![2u8; W * H]);
            k += 1;
        }
        let still = frame(7, 170, 20);
        for _ in 0..60 {
            a.push(fps.frames_to_time(k), &still);
            k += 1;
        }
        let r = a.finish(Time::from_secs(5), &VideoParams::default());
        let starts: Vec<i64> = r
            .shots
            .iter()
            .map(|s| fps.time_to_frames_round(s.start))
            .collect();
        assert_eq!(starts, vec![0, 60, 90], "{:?}", r.shots);
        assert_eq!(r.shots[2].end, Time::from_secs(5));
        assert_eq!(r.black, vec![(Time::from_secs(2), Time::from_secs(3))]);
        assert_eq!(r.frozen, vec![(Time::from_secs(3), Time::from_secs(5))]);
        assert!(r.shots[0].motion > r.shots[2].motion);
        assert!(r.shots[2].luma > r.shots[0].luma);
        assert!(r.shots[1].rep >= r.shots[1].start && r.shots[1].rep < r.shots[1].end);
    }

    #[test]
    fn steady_noise_is_one_shot() {
        let fps = cinecut_core::Rate::fps(25);
        let mut a = VideoAnalyzer::new(W, H);
        for i in 0..100 {
            a.push(fps.frames_to_time(i as i64), &frame(i, 100, 30));
        }
        let r = a.finish(Time::from_secs(4), &VideoParams::default());
        assert_eq!(r.shots.len(), 1, "{:?}", r.shots);
        assert!(r.frozen.is_empty() && r.black.is_empty());
    }

    #[test]
    fn flash_is_not_two_cuts() {
        let fps = cinecut_core::Rate::fps(30);
        let mut a = VideoAnalyzer::new(W, H);
        for i in 0..90 {
            let level = if (40..42).contains(&i) { 240 } else { 60 };
            a.push(fps.frames_to_time(i), &frame(i as u32, level, 4));
        }
        let r = a.finish(Time::from_secs(3), &VideoParams::default());
        assert!(
            r.shots.len() <= 2,
            "a 2-frame flash must not create a 67 ms shot: {:?}",
            r.shots
        );
    }
}

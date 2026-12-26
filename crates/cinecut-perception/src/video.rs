//! Streaming structural video analysis over small grayscale frames.
//!
//! The media backend decodes every frame at a tiny size (64x36 luma) and pushes it here with
//! its presentation time. Per frame we keep only a few statistics, so memory is O(frames)
//! bytes-scale and independent of resolution. From those we derive:
//! - hard cuts (adaptive frame-difference + histogram-change detector),
//! - black ranges (dark and flat frames),
//! - frozen ranges (near-identical consecutive frames, excluding black),
//! - per-shot motion (mean absolute frame difference) and exposure (mean luma),
//! - gradual transitions: dissolves and fades over 6 frames to 3 s that move monotonically
//!   and in a straight line away from the first frame (on a 16x9 thumbnail, the frames in
//!   between lie between the ends, as a blend's do: d(a,m) + d(m,b) ≈ d(a,b); a camera move or
//!   zoom does not). A fade has a black end; a dissolve has a dip in contrast half way (a blend
//!   of two unrelated pictures has less contrast than either; an exposure ramp does not). A
//!   gradual transition splits shots at its middle.

use cinecut_model::time::Time;
use serde::{Deserialize, Serialize};

pub const ANALYSIS_VERSION: u32 = 3;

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
    /// A 16x9 thumbnail of the frame (block means of the analysis frame).
    pub thumb: [u8; THUMB],
}

/// Thumbnail size used to follow gradual changes (16x9).
pub const THUMB: usize = 144;

/// A gradual transition found in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GradualKind {
    Dissolve,
    FadeIn,
    FadeOut,
}

impl GradualKind {
    pub fn name(self) -> &'static str {
        match self {
            GradualKind::Dissolve => "dissolve",
            GradualKind::FadeIn => "fade in",
            GradualKind::FadeOut => "fade out",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Gradual {
    pub kind: GradualKind,
    /// The first and the last frame of the change (`end` is the frame after it).
    pub start: Time,
    pub end: Time,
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
    /// Variance of the Laplacian of the representative frame at 320 px (higher is sharper);
    /// `None` for flat frames or when not measured.
    #[serde(default)]
    pub sharpness: Option<f32>,
}

/// Shots measuring a sharpness below this are reported as blurry (`BLURRY_SHOT`). Measured
/// at 320 px on 1080p test images: 235-1618 sharp, 59-156 after a Gaussian blur of sigma 4,
/// 15-33 after sigma 8.
pub const BLURRY_LIMIT: f32 = 30.0;

/// Variance of the 4-neighbour Laplacian of an RGB image's luma, or `None` when the image
/// is nearly flat (luma standard deviation below 10), where sharpness means nothing.
pub fn sharpness(img: &crate::Image) -> Option<f32> {
    let (w, h) = (img.w as usize, img.h as usize);
    if w < 3 || h < 3 {
        return None;
    }
    let luma: Vec<f32> = (0..w * h)
        .map(|i| {
            let [r, g, b] = img.get((i % w) as u32, (i / w) as u32);
            0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32
        })
        .collect();
    let n = luma.len() as f32;
    let mean = luma.iter().sum::<f32>() / n;
    let std = (luma.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n).sqrt();
    if std < 10.0 {
        return None;
    }
    let mut lap = Vec::with_capacity((w - 2) * (h - 2));
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let c = luma[y * w + x];
            lap.push(
                luma[y * w + x - 1]
                    + luma[y * w + x + 1]
                    + luma[(y - 1) * w + x]
                    + luma[(y + 1) * w + x]
                    - 4.0 * c,
            );
        }
    }
    let m = lap.iter().sum::<f32>() / lap.len() as f32;
    Some(lap.iter().map(|v| (v - m) * (v - m)).sum::<f32>() / lap.len() as f32)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoAnalysis {
    pub version: u32,
    pub frames: u64,
    pub duration: Time,
    pub shots: Vec<Shot>,
    pub black: Vec<(Time, Time)>,
    pub frozen: Vec<(Time, Time)>,
    /// Dissolves and fades (absent in analyses cached before version 2).
    #[serde(default)]
    pub gradual: Vec<Gradual>,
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
    /// Gradual transitions: at least this many frames, at most this long, at least this
    /// much mean absolute change (0..255) between their ends.
    pub gradual_frames: usize,
    pub max_gradual: Time,
    pub gradual_change: f32,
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
            gradual_frames: 6,
            max_gradual: Time::from_secs(3),
            gradual_change: 8.0,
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
            thumb: thumbnail(px, self.w, self.h),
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
    pub fn retime_uniform(&mut self, rate: cinecut_model::Rate) {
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

/// Block means of a `w` x `h` frame on a 16x9 grid.
fn thumbnail(px: &[u8], w: usize, h: usize) -> [u8; THUMB] {
    let mut sum = [0u32; THUMB];
    let mut cnt = [0u32; THUMB];
    for (i, &p) in px.iter().enumerate() {
        let (x, y) = (i % w.max(1), i / w.max(1));
        let k = (y * 9 / h.max(1)).min(8) * 16 + (x * 16 / w.max(1)).min(15);
        sum[k] += p as u32;
        cnt[k] += 1;
    }
    let mut out = [0u8; THUMB];
    for k in 0..THUMB {
        out[k] = (sum[k] / cnt[k].max(1)) as u8;
    }
    out
}

/// Mean absolute difference of two thumbnails (0..255).
fn tdist(a: &FrameStat, b: &FrameStat) -> f32 {
    let d: u32 = a
        .thumb
        .iter()
        .zip(&b.thumb)
        .map(|(x, y)| x.abs_diff(*y) as u32)
        .sum();
    d as f32 / THUMB as f32
}

/// The frames between `i` and `j` lie on the straight path between them (as a blend's do),
/// checked at a quarter, half and three quarters.
fn collinear(stats: &[FrameStat], i: usize, j: usize) -> bool {
    let total = tdist(&stats[i], &stats[j]);
    [1, 2, 3].iter().all(|q| {
        let k = i + (j - i) * q / 4;
        let (a, b) = (tdist(&stats[i], &stats[k]), tdist(&stats[k], &stats[j]));
        a + b <= total * 1.15 + 1.0 && (a - total * *q as f32 / 4.0).abs() <= total * 0.2 + 1.0
    })
}

/// Dissolves and fades: windows of `gradual_frames` frames to `max_gradual` without a hard
/// cut, in which every frame changes (MAD >= 0.5), the thumbnail moves monotonically away
/// from the first frame by at least `gradual_change` in total and the frames lie on the
/// straight path between the ends (`collinear`). A window ending (starting) on black is a fade
/// out (in); otherwise it is a dissolve only when the contrast half way dips below 90 % of the
/// mean of its ends and the mean luma half way lies near the mean of its ends.
pub fn detect_gradual(stats: &[FrameStat], cuts: &[usize], params: &VideoParams) -> Vec<Gradual> {
    let is_black = |s: &FrameStat| s.luma <= params.black_luma && s.std <= params.black_std;
    let mut out = Vec::new();
    let mut i = 0;
    while i + params.gradual_frames < stats.len() {
        // Extend while the frames keep moving away from the first one.
        let (mut j, mut drift) = (i, 0.0f32);
        while j + 1 < stats.len() {
            let s = &stats[j + 1];
            if s.mad < 0.5 || s.pts.saturating_sub(stats[i].pts) > params.max_gradual {
                break;
            }
            let d = tdist(&stats[i], s);
            if d + 0.5 < drift {
                break;
            }
            drift = drift.max(d);
            j += 1;
        }
        // The longest straight stretch from i (a hard cut inside is never straight).
        while j - i >= params.gradual_frames && !collinear(stats, i, j) {
            j -= 1;
        }
        // Drop slow frames at either end (camera motion around a blend moves less per frame
        // than the blend itself).
        if j - i >= params.gradual_frames {
            let mut steps: Vec<f32> = (i..j).map(|k| tdist(&stats[k], &stats[k + 1])).collect();
            let med = median(&mut steps);
            while j > i && tdist(&stats[i], &stats[i + 1]) < 0.5 * med {
                i += 1;
            }
            while j > i && tdist(&stats[j - 1], &stats[j]) < 0.5 * med {
                j -= 1;
            }
        }
        let _ = cuts;
        if j - i >= params.gradual_frames && tdist(&stats[i], &stats[j]) >= params.gradual_change {
            let (a, b, m) = (&stats[i], &stats[j], &stats[(i + j) / 2]);
            let kind = match (is_black(a), is_black(b)) {
                (false, true) => Some(GradualKind::FadeOut),
                (true, false) => Some(GradualKind::FadeIn),
                (false, false) => {
                    let dip = m.std < 0.9 * (a.std + b.std) / 2.0;
                    let blend = (m.luma - (a.luma + b.luma) / 2.0).abs()
                        <= 0.25 * (a.luma - b.luma).abs() + 3.0;
                    (dip && blend).then_some(GradualKind::Dissolve)
                }
                (true, true) => None,
            };
            if let Some(kind) = kind {
                let end = stats.get(j + 1).map(|s| s.pts).unwrap_or(b.pts);
                out.push(Gradual {
                    kind,
                    start: a.pts,
                    end,
                });
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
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
        } else if let Some(st) = start.take()
            && s.pts.saturating_sub(st) >= min
        {
            out.push((st, s.pts));
        }
        if i + 1 == stats.len()
            && let Some(st) = start.take()
            && end.saturating_sub(st) >= min
        {
            out.push((st, end));
        }
    }
    out
}

pub fn analyze(stats: &[FrameStat], duration: Time, params: &VideoParams) -> VideoAnalysis {
    let end = duration.max(stats.last().map(|s| s.pts).unwrap_or(Time::ZERO));
    let mut cuts = detect_cuts(stats, params);
    let gradual = detect_gradual(stats, &cuts, params);
    // A hard cut found inside a gradual transition is part of it.
    cuts.retain(|&c| {
        !gradual
            .iter()
            .any(|g| stats[c].pts >= g.start && stats[c].pts < g.end)
    });
    // A gradual transition splits shots at its middle frame.
    let mut bounds = vec![0usize];
    bounds.extend(cuts.iter().copied());
    for g in &gradual {
        let lo = stats.iter().position(|s| s.pts >= g.start).unwrap_or(0);
        let hi = stats
            .iter()
            .position(|s| s.pts >= g.end)
            .unwrap_or(stats.len());
        let mid = (lo + hi) / 2;
        if mid > 0 && mid < stats.len() {
            bounds.push(mid);
        }
    }
    bounds.sort_unstable();
    bounds.dedup();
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
            sharpness: None,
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
        if let Some(i) = stats.iter().position(|s| s.pts == r.0)
            && i > 0
        {
            r.0 = stats[i - 1].pts;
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
        gradual,
    }
}

/// The mean relative luminance of an 8x8 grid of cells of a frame, row by row, in linear light
/// as WCAG defines it (sRGB transfer, BT.709 weights): what [`flashes`] reads.
pub type Grid = [f32; 64];

/// A change of relative luminance of at least this much is a transition (WCAG 2.3.1)...
pub const FLASH_CHANGE: f32 = 0.10;
/// ...when the darker of its two sides is below this.
pub const FLASH_DARK: f32 = 0.80;
/// More flashes (pairs of opposing transitions) than this in one second is flashing.
pub const FLASHES_PER_SECOND: usize = 3;
/// Cells of one 3x3 block that must flash in the same second: 7 cells are 11 % of the frame,
/// the area WCAG names (25 % of 10 degrees of view, 341x256 pixels of a 1024x768 screen).
pub const FLASH_CELLS: usize = 7;

/// Where a picture flashes: frames `first..=last` of the series, and the most flashes one cell
/// of the flashing area made within one second there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flashing {
    pub first: usize,
    pub last: usize,
    pub flashes: usize,
}

/// Flashes over consecutive frames at `fps` (WCAG 2.3.1, general flashes): in some second, at
/// least [`FLASH_CELLS`] cells of one 3x3 block each make more than [`FLASHES_PER_SECOND`]
/// flashes. Each cell is followed on its own: its brightness turns where it has moved by at
/// least [`FLASH_CHANGE`] since the last turn, and a move counts when its darker end is below
/// [`FLASH_DARK`]; a move happens at the frame that reaches its end. Saturated red flashes are
/// not judged. Overlapping seconds are merged.
pub fn flashes(grids: &[Grid], fps: cinecut_model::Rate) -> Vec<Flashing> {
    let n = grids.len();
    if n < 2 || fps.num == 0 || fps.den == 0 {
        return Vec::new();
    }
    // Frames of one second after a frame f: f + d with d * den < num.
    let second = (fps.num as usize).div_ceil(fps.den as usize);
    let moves: Vec<Vec<usize>> = (0..64)
        .map(|c| transitions(grids.iter().map(|g| g[c])))
        .collect();
    // Prefix counts per cell: moves before frame k.
    let before: Vec<Vec<u32>> = moves
        .iter()
        .map(|m| {
            let mut p = vec![0u32; n + 1];
            for &k in m {
                p[k + 1] += 1;
            }
            for k in 0..n {
                p[k + 1] += p[k];
            }
            p
        })
        .collect();
    // Seconds start where some cell moves.
    let mut starts: Vec<usize> = moves.iter().flatten().copied().collect();
    starts.sort_unstable();
    starts.dedup();
    let enough = 2 * (FLASHES_PER_SECOND as u32 + 1);
    let mut out: Vec<Flashing> = Vec::new();
    for f in starts {
        let end = (f + second).min(n);
        let count = |c: usize| before[c][end] - before[c][f];
        let mut found: Option<(u32, usize)> = None;
        for by in 0..6 {
            for bx in 0..6 {
                let cells = (0..9).map(|i| (by + i / 3) * 8 + bx + i % 3);
                let flashing: Vec<usize> = cells.filter(|&c| count(c) >= enough).collect();
                if flashing.len() < FLASH_CELLS {
                    continue;
                }
                let most = flashing.iter().map(|&c| count(c)).max().unwrap_or(0);
                // Moves are in order: the last one of the second.
                let last = flashing
                    .iter()
                    .filter_map(|&c| {
                        let m = &moves[c];
                        m.get(m.partition_point(|&k| k < end).checked_sub(1)?)
                            .copied()
                    })
                    .max()
                    .unwrap_or(f);
                found = Some(match found {
                    Some((m, l)) => (m.max(most), l.max(last)),
                    None => (most, last),
                });
            }
        }
        let Some((most, last)) = found else { continue };
        let flashes = most as usize / 2;
        match out.last_mut() {
            Some(prev) if f <= prev.last => {
                prev.last = prev.last.max(last);
                prev.flashes = prev.flashes.max(flashes);
            }
            _ => out.push(Flashing {
                first: f,
                last,
                flashes,
            }),
        }
    }
    out
}

/// The frames where the brightness of one cell completes a move that counts (see [`flashes`]).
fn transitions(series: impl Iterator<Item = f32>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut series = series.enumerate();
    let Some((_, first)) = series.next() else {
        return out;
    };
    let mut count = |from: f32, to: f32, at: usize| {
        if from.min(to) < FLASH_DARK {
            out.push(at);
        }
    };
    // Before the first move: the lowest and highest so far. Then the extreme being extended
    // (rising: the highest since the last turn; falling: the lowest) and where the move began.
    let (mut lo, mut lo_at, mut hi, mut hi_at) = (first, 0, first, 0);
    let mut rising: Option<bool> = None;
    let (mut from, mut ext, mut ext_at) = (first, first, 0);
    for (k, v) in series {
        match rising {
            None => {
                if v < lo {
                    (lo, lo_at) = (v, k);
                }
                if v > hi {
                    (hi, hi_at) = (v, k);
                }
                if hi - lo >= FLASH_CHANGE {
                    let up = lo_at < hi_at;
                    rising = Some(up);
                    (from, ext, ext_at) = if up { (lo, hi, hi_at) } else { (hi, lo, lo_at) };
                }
            }
            Some(up) => {
                let further = if up { v > ext } else { v < ext };
                if further {
                    (ext, ext_at) = (v, k);
                } else if (ext - v).abs() >= FLASH_CHANGE {
                    count(from, ext, ext_at);
                    rising = Some(!up);
                    (from, ext, ext_at) = (ext, v, k);
                }
            }
        }
    }
    if rising.is_some() {
        count(from, ext, ext_at);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_model::Rate;

    /// Grids where the cells in `cells` take `level(k)` at frame k and the rest stay at 0.2.
    fn series(n: usize, cells: &[usize], level: impl Fn(usize) -> f32) -> Vec<Grid> {
        (0..n)
            .map(|k| {
                let mut g = [0.2f32; 64];
                for &c in cells {
                    g[c] = level(k);
                }
                g
            })
            .collect()
    }

    /// Dark (0.1) until the first switch, then bright (0.9) and dark in turn at each switch.
    fn switches(at: &'static [usize]) -> impl Fn(usize) -> f32 {
        move |k| {
            if at.iter().filter(|&&s| s <= k).count() % 2 == 1 {
                0.9
            } else {
                0.1
            }
        }
    }

    /// A square wave of `hz` full cycles a second at `fps`, starting dark.
    fn blink(hz: f64, fps: Rate) -> impl Fn(usize) -> f32 {
        move |k| {
            let t = k as f64 * f64::from(fps.den) / f64::from(fps.num);
            if (t * hz * 2.0).floor() as i64 % 2 == 1 {
                0.9
            } else {
                0.1
            }
        }
    }

    const ALL: [usize; 64] = {
        let mut a = [0usize; 64];
        let mut i = 0;
        while i < 64 {
            a[i] = i;
            i += 1;
        }
        a
    };

    #[test]
    fn three_flashes_in_a_second_are_allowed_and_four_are_not() {
        let fps = Rate { num: 25, den: 1 };
        // Six moves (three flashes) within frames 5..=25, then steady.
        let three = series(75, &ALL, switches(&[5, 9, 13, 17, 21, 25]));
        assert!(flashes(&three, fps).is_empty());
        // Eight moves (four flashes) within frames 5..=26: less than a second.
        let four = series(75, &ALL, switches(&[5, 8, 11, 14, 17, 20, 23, 26]));
        assert_eq!(
            flashes(&four, fps),
            vec![Flashing {
                first: 5,
                last: 26,
                flashes: 4
            }]
        );
        // Eight moves whose first and last are exactly one second apart: not in one second.
        let spread = series(75, &ALL, switches(&[5, 8, 12, 15, 19, 22, 26, 30]));
        assert!(flashes(&spread, fps).is_empty());
    }

    #[test]
    fn slow_and_small_changes_are_not_flashes() {
        let fps = Rate { num: 25, den: 1 };
        // A fade from black to white over two seconds is one move.
        let fade = series(50, &ALL, |k| k as f32 / 49.0);
        assert!(flashes(&fade, fps).is_empty());
        assert_eq!(transitions(fade.iter().map(|g| g[0])), vec![49]);
        // Changes of 0.09 at 10 Hz are no moves at all.
        let small = series(50, &ALL, |k| if (k / 2) % 2 == 0 { 0.30 } else { 0.39 });
        assert!(transitions(small.iter().map(|g| g[0])).is_empty());
        assert!(flashes(&small, fps).is_empty());
        // Between bright and brighter (the darker side above 0.8) nothing counts.
        let bright = series(50, &ALL, |k| if (k / 2) % 2 == 0 { 0.85 } else { 1.0 });
        assert!(transitions(bright.iter().map(|g| g[0])).is_empty());
        assert!(flashes(&bright, fps).is_empty());
    }

    #[test]
    fn small_areas_do_not_flash() {
        let fps = Rate { num: 25, den: 1 };
        // The blinking dot of a viewfinder: one cell at 1 Hz.
        assert!(flashes(&series(250, &[9], blink(1.0, fps)), fps).is_empty());
        // Even fast, one cell is too small.
        assert!(flashes(&series(250, &[9], blink(8.0, fps)), fps).is_empty());
        // Seven cells of a 3x3 block are enough, six are not.
        let block = [0, 1, 2, 8, 9, 10, 16, 17, 18];
        assert!(!flashes(&series(250, &block[..7], blink(5.0, fps)), fps).is_empty());
        assert!(flashes(&series(250, &block[..6], blink(5.0, fps)), fps).is_empty());
        // Seven cells spread over the frame are not one area.
        let spread = [0, 7, 27, 36, 56, 63, 31];
        assert!(flashes(&series(250, &spread, blink(5.0, fps)), fps).is_empty());
    }

    #[test]
    fn blinking_at_three_and_four_a_second_at_every_rate() {
        for fps in [
            Rate { num: 24, den: 1 },
            Rate { num: 25, den: 1 },
            Rate {
                num: 30_000,
                den: 1_001,
            },
            Rate { num: 60, den: 1 },
        ] {
            let frames = (10 * fps.num / fps.den) as usize;
            let three = series(frames, &ALL, blink(3.0, fps));
            assert!(flashes(&three, fps).is_empty(), "3 Hz at {fps:?}");
            let four = series(frames, &ALL, blink(4.0, fps));
            let found = flashes(&four, fps);
            assert_eq!(found.len(), 1, "4 Hz at {fps:?}: {found:?}");
            assert_eq!(found[0].flashes, 4, "4 Hz at {fps:?}");
            assert!(found[0].first <= fps.num as usize / fps.den as usize / 4 + 1);
            assert!(found[0].last >= frames - fps.num as usize / fps.den as usize / 4 - 1);
        }
    }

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

    /// A frame of smooth random-ish texture (low-frequency, so the 16x9 thumbnail sees it).
    fn texture(seed: u32, shift: usize, gain: f32) -> Vec<u8> {
        (0..W * H)
            .map(|i| {
                let (x, y) = ((i % W + shift) as u32, (i / W) as u32);
                let v = ((x / 4)
                    .wrapping_mul(2654435761)
                    .wrapping_add(seed.wrapping_mul(97))
                    ^ (y / 4).wrapping_mul(40503))
                    % 200;
                ((v as f32 + 28.0) * gain).min(255.0) as u8
            })
            .collect()
    }

    fn run(frames: &[Vec<u8>]) -> VideoAnalysis {
        let mut a = VideoAnalyzer::new(W, H);
        for (k, f) in frames.iter().enumerate() {
            a.push(Rate::fps(30).frames_to_time(k as i64), f);
        }
        let d = Rate::fps(30).frames_to_time(frames.len() as i64);
        a.finish(d, &VideoParams::default())
    }

    fn blend(a: &[u8], b: &[u8], t: f32) -> Vec<u8> {
        a.iter()
            .zip(b)
            .map(|(x, y)| (*x as f32 * (1.0 - t) + *y as f32 * t).round() as u8)
            .collect()
    }

    #[test]
    fn sharpness_ranks_detail_and_skips_flat_frames() {
        let mut sharp = crate::Image::new(64, 64, [0, 0, 0]);
        for y in 0..64 {
            for x in 0..64 {
                if (x / 2 + y / 2) % 2 == 0 {
                    sharp.set(x, y, [255, 255, 255]);
                }
            }
        }
        let soft = sharp.resize(8, 8).resize(64, 64);
        let (s, b) = (sharpness(&sharp).unwrap(), sharpness(&soft).unwrap_or(0.0));
        assert!(s > 1000.0 && b < s / 10.0, "{s} vs {b}");
        assert_eq!(sharpness(&crate::Image::new(64, 64, [90, 90, 90])), None);
    }

    #[test]
    fn finds_dissolves_and_fades_but_not_motion() {
        let fps = Rate::fps(30);
        let (a, b) = (texture(1, 0, 1.0), texture(2, 0, 1.0));
        // 30 frames of A (slight noise so frames change), a 15-frame dissolve, 30 of B.
        let mut frames: Vec<Vec<u8>> = (0..30).map(|k| texture(1, (k % 2) as usize, 1.0)).collect();
        frames.extend((1..=15).map(|k| blend(&a, &b, k as f32 / 15.0)));
        frames.extend((0..30).map(|k| texture(2, (k % 2) as usize, 1.0)));
        let v = run(&frames);
        assert_eq!(v.gradual.len(), 1, "{:?}", v.gradual);
        let g = v.gradual[0];
        assert_eq!(g.kind, GradualKind::Dissolve);
        let (s, e) = (
            fps.time_to_frames_round(g.start),
            fps.time_to_frames_round(g.end),
        );
        assert!((28..=31).contains(&s) && (44..=46).contains(&e), "{s}..{e}");
        assert_eq!(v.shots.len(), 2, "split at the middle");
        // A fade to black over 12 frames.
        let mut frames: Vec<Vec<u8>> = (0..30).map(|k| texture(3, (k % 2) as usize, 1.0)).collect();
        frames.extend((1..=12).map(|k| texture(3, 0, 1.0 - k as f32 / 12.0)));
        frames.extend((0..20).map(|_| vec![0u8; W * H]));
        let v = run(&frames);
        assert_eq!(
            v.gradual.iter().map(|g| g.kind).collect::<Vec<_>>(),
            vec![GradualKind::FadeOut]
        );
        // A pan (texture moving 1 px per frame) and an exposure ramp are not transitions.
        let pan: Vec<Vec<u8>> = (0..60).map(|k| texture(4, k, 1.0)).collect();
        assert!(run(&pan).gradual.is_empty(), "{:?}", run(&pan).gradual);
        let ramp: Vec<Vec<u8>> = (0..40)
            .map(|k| texture(5, 0, 1.0 - k as f32 / 80.0))
            .collect();
        assert!(run(&ramp).gradual.is_empty(), "{:?}", run(&ramp).gradual);
    }

    #[test]
    fn finds_cuts_black_and_freeze() {
        let fps = cinecut_model::Rate::fps(30);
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
        let fps = cinecut_model::Rate::fps(25);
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
        let fps = cinecut_model::Rate::fps(30);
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

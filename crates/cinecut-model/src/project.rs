//! The versioned, serializable, backend-independent project model.
//!
//! Range semantics: every range is half-open `[start, end)` in flicks. Source ranges are
//! measured from the first presented frame of the asset (source time 0), never from raw
//! container timestamps. A clip's timeline length is its source length divided by its speed,
//! quantized to whole timeline frames (nearest, ties to even); the effective source out
//! point is `src_in + speed · frames / fps`, which is what renders.
//!
//! Tracks: `V1` (always `tracks[0]`) is magnetic video with linked source audio; a `transition`
//! item between two clips overlaps them (a dissolve of d frames starts the next clip d frames
//! before the previous one ends, so the timeline gets d frames shorter). `A2`, present
//! only while it has items, holds *positioned* audio items (music, ambience): each plays its
//! clip's exact source range from timeline time `at`, sample-accurate and not frame-quantized.
//! Overlay video tracks `V2`..`V9` (present only while they have items) hold positioned
//! clips drawn over V1 in track order: each starts at the frame nearest to `at`, lasts the
//! clip's frame count, and is placed by the clip's `Transform` (picture in picture).
//!
//! Drawings and effects (`effect`): an asset may be a source Cinecut draws (`Asset::drawing`),
//! and a clip may carry effects (`Clip::fx`) defined in `Project::effects`. A project that has
//! either is written as format version 2, so an older Cinecut refuses it instead of rendering
//! without them; every other project stays version 1, byte for byte.

use crate::effect::{Drawing, EffectDef, EffectPart, EffectUse};
use crate::time::{FLICKS, Rate, Speed, Time, div_round};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

pub const PROJECT_FORMAT: &str = "cinecut-project";
/// The newest format version this build reads and writes. Version 1 is a project without
/// drawings and effects (all that 0.5.0 knew); version 2 has at least one of them.
pub const PROJECT_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub format: String,
    pub version: u32,
    pub name: String,
    pub settings: Settings,
    #[serde(default)]
    pub assets: BTreeMap<String, Asset>,
    #[serde(default)]
    pub clips: BTreeMap<String, Clip>,
    pub timeline: Timeline,
    #[serde(default)]
    pub annotations: BTreeMap<String, Annotation>,
    /// Text titles shown by the `T1` track (omitted from the file when there are none).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub titles: BTreeMap<String, Title>,
    /// Subtitle cues in timeline time (omitted when there are none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitles: Option<crate::subtitle::Subtitles>,
    /// Timeline markers, sorted by time (omitted when there are none). Positioned, not
    /// magnetic: V1 edits never move them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// Nested sequences: named lists of V1 items (clips, gaps, dissolves, sequences) that
    /// V1 uses like clips (omitted when there are none).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sequences: BTreeMap<String, Vec<Item>>,
    /// Effect definitions by name, each with the texts it needs (omitted when there are none).
    /// Re-defining one changes every use, like a sequence.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub effects: BTreeMap<String, EffectDef>,
    /// Named scalar values bound by Cine-Pipe statements (`t0 = 12.4s`).
    #[serde(default)]
    pub values: BTreeMap<String, Scalar>,
    /// Positioned items that follow a V1 clip — overlay and audio-track clips by clip id,
    /// titles by title id — so V1 edits carry them along (`follow_anchors`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub anchors: BTreeMap<String, Anchor>,
    #[serde(default)]
    pub counters: Counters,
    /// Session revision at the time of saving, so revision numbers continue across sessions.
    /// Not part of the content identity.
    #[serde(default)]
    pub saved_rev: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub fps: Rate,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    #[serde(default)]
    pub lint: LintPolicy,
    /// Integrated loudness target of renders in LUFS (`None`: no normalization). Omitted from
    /// the file when unset, so projects without a target keep their content id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness: Option<f64>,
    /// Grade and LUT of the whole frame (before titles); omitted when neutral.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<crate::look::Look>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            fps: Rate::fps(30),
            width: 1920,
            height: 1080,
            sample_rate: 48_000,
            lint: LintPolicy::default(),
            loudness: None,
            look: None,
        }
    }
}

/// Configurable thresholds and suppressions for craftsmanship lint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LintPolicy {
    /// Clips shorter than this trigger `SHORT_CLIP`.
    pub min_clip: Time,
    /// Lint codes to suppress (warnings and infos only; errors cannot be suppressed).
    #[serde(default)]
    pub ignore: Vec<String>,
}

impl Default for LintPolicy {
    fn default() -> Self {
        LintPolicy {
            min_clip: Time::from_millis(500),
            ignore: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counters {
    pub clip: u64,
    pub asset: u64,
    pub annotation: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub title: u64,
    /// Drawn assets made so far (`d1`, `d2`, …); stored only once used.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub drawing: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Immutable source media referenced by the project. Source files are never modified.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    pub id: String,
    /// Absolute, canonical path.
    pub path: String,
    /// Content fingerprint (see `cinecut-media`), used for cache identity and staleness.
    pub fingerprint: String,
    pub media: MediaInfo,
    /// A source Cinecut draws instead of a file (omitted for footage). Its `path` is empty and
    /// its `media` a silent picture of the project's size and rate (`drawn_media`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drawing: Option<Box<Drawing>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub container: String,
    /// Longest stream duration, from source time 0.
    pub duration: Time,
    /// Container start timestamp (informational; source time 0 maps to it).
    pub start: Time,
    pub size_bytes: u64,
    pub bit_rate: Option<u64>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
    /// Number of audio streams (only the first is used in v0.1).
    #[serde(default)]
    pub audio_streams: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoInfo {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    /// Size on screen: rotation metadata applied (what decoders present) and, for
    /// non-square pixels, the width scaled by the sample aspect ratio (rounded to even).
    pub display_width: u32,
    pub display_height: u32,
    /// Rotation in degrees from display-matrix metadata (counter-clockwise, as reported).
    pub rotation: i32,
    /// Average frame rate.
    pub rate: Rate,
    /// True when the stream reports a variable frame rate (`r_frame_rate != avg_frame_rate`).
    pub vfr: bool,
    pub duration: Option<Time>,
    pub frames: Option<u64>,
    pub pix_fmt: Option<String>,
    pub color_space: Option<String>,
    pub color_transfer: Option<String>,
    pub color_primaries: Option<String>,
    pub color_range: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioInfo {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub layout: Option<String>,
    pub duration: Option<Time>,
}

impl Asset {
    /// Usable video duration (video stream duration when known).
    pub fn video_duration(&self) -> Time {
        self.media
            .video
            .as_ref()
            .and_then(|v| v.duration)
            .unwrap_or(self.media.duration)
    }

    /// Usable audio duration (audio stream duration when known).
    pub fn audio_duration(&self) -> Time {
        self.media
            .audio
            .as_ref()
            .and_then(|a| a.duration)
            .unwrap_or(self.media.duration)
    }

    pub fn file_name(&self) -> &str {
        self.path.rsplit(['/', '\\']).next().unwrap_or(&self.path)
    }

    /// True for a source Cinecut draws (no file).
    pub fn is_drawn(&self) -> bool {
        self.drawing.is_some()
    }

    /// A drawn source of length `dur`. Its fingerprint is a hash of the drawing and its length,
    /// so caches tell drawings apart; its size and rate follow the settings (`settle_drawings`).
    pub fn drawn(id: impl Into<String>, drawing: Drawing, dur: Time, settings: &Settings) -> Asset {
        let text = serde_json::to_vec(&(&drawing, dur)).unwrap_or_default();
        Asset {
            id: id.into(),
            path: String::new(),
            fingerprint: format!("drawing-{:016x}", fnv1a64(&text)),
            media: drawn_media(settings, dur),
            drawing: Some(Box::new(drawing)),
        }
    }
}

/// What a drawn source of length `dur` is: a picture of the project's size and rate, tagged
/// BT.709 limited range like the timeline (so it needs no conversion), and no sound.
pub fn drawn_media(settings: &Settings, dur: Time) -> MediaInfo {
    let (w, h, fps) = (settings.width, settings.height, settings.fps);
    let bt709 = || Some("bt709".to_string());
    MediaInfo {
        container: "drawing".into(),
        duration: dur,
        start: Time::ZERO,
        size_bytes: 0,
        bit_rate: None,
        video: Some(VideoInfo {
            codec: "drawing".into(),
            width: w,
            height: h,
            display_width: w,
            display_height: h,
            rotation: 0,
            rate: fps,
            vfr: false,
            duration: Some(dur),
            frames: Some(fps.time_to_frames_round(dur).max(0) as u64),
            pix_fmt: None,
            color_space: bt709(),
            color_transfer: bt709(),
            color_primaries: bt709(),
            color_range: Some("tv".into()),
        }),
        audio: None,
        audio_streams: 0,
    }
}

/// A placement-independent description of a piece of source media.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: String,
    pub asset: String,
    pub src_in: Time,
    pub src_out: Time,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub fade_in: Time,
    #[serde(default)]
    pub fade_out: Time,
    /// Size, position, opacity and crop on an overlay track (omitted when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<Transform>,
    /// Playback speed (omitted when 1): the clip plays `src_len / speed` of timeline time.
    #[serde(default, skip_serializing_if = "Speed::is_one")]
    pub speed: Speed,
    /// Keyframes (omitted when there are none), at clip-local timeline times.
    #[serde(default, skip_serializing_if = "Keys::is_empty")]
    pub keys: Box<Keys>,
    /// Grade and LUT of this clip's picture (omitted when neutral; boxed: most clips have none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<Box<crate::look::Look>>,
    /// On an audio track: turned down while V1 is heard (omitted when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duck: Option<Box<crate::duck::Duck>>,
    /// Target loudness of the clip's sound in LUFS: renders measure its source range and set
    /// the gain to reach it (peaks kept under −1 dBFS); omitted when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<f64>,
    /// Effects on the picture, in the order applied (omitted when there are none). They come
    /// after speed and look, before transform and fades; the sound is untouched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<EffectUse>,
}

/// Where a positioned item goes relative to a V1 clip: its start (or end) plus `offset`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub clip: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub end: bool,
    pub offset: Time,
}

/// A keyframe: value `v` at clip-local timeline time `at` (from the clip's first frame), and
/// the curve the value follows from this key to the next.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Key {
    pub at: Time,
    pub v: f64,
    #[serde(flatten)]
    pub curve: Curve,
}

impl Key {
    pub fn new(at: Time, v: f64) -> Key {
        Key {
            at,
            v,
            curve: Curve::default(),
        }
    }
}

/// A position keyframe: the picture's centre at (`x`, `y`) fractions of the frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PosKey {
    pub at: Time,
    pub x: f64,
    pub y: f64,
    #[serde(flatten)]
    pub curve: Curve,
}

impl PosKey {
    /// The horizontal position as a key (with this key's curve).
    pub fn x(&self) -> Key {
        Key {
            at: self.at,
            v: self.x,
            curve: self.curve,
        }
    }
    pub fn y(&self) -> Key {
        Key {
            at: self.at,
            v: self.y,
            curve: self.curve,
        }
    }
}

/// How a value moves from one key to the next, as a function of the progress `u` in `[0, 1]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ease {
    /// `u`.
    #[default]
    Linear,
    /// Slow start and end (smoothstep): `3u² − 2u³`.
    Ease,
    /// Slow start: `u²`.
    EaseIn,
    /// Slow end: `1 − (1 − u)²`.
    EaseOut,
    /// The value stays until the next key, then jumps.
    Hold,
}

impl Ease {
    pub const ALL: [Ease; 5] = [
        Ease::Linear,
        Ease::Ease,
        Ease::EaseIn,
        Ease::EaseOut,
        Ease::Hold,
    ];

    pub fn is_linear(&self) -> bool {
        *self == Ease::Linear
    }

    pub fn name(self) -> &'static str {
        match self {
            Ease::Linear => "linear",
            Ease::Ease => "ease",
            Ease::EaseIn => "ease_in",
            Ease::EaseOut => "ease_out",
            Ease::Hold => "hold",
        }
    }

    pub fn parse(name: &str) -> Option<Ease> {
        Ease::ALL.into_iter().find(|e| e.name() == name)
    }

    /// The curve at `x` in `[0, 1]` (hold: 0 before 1).
    pub fn f(self, x: f64) -> f64 {
        match self {
            Ease::Linear => x,
            Ease::Ease => x * x * (3.0 - 2.0 * x),
            Ease::EaseIn => x * x,
            Ease::EaseOut => x * (2.0 - x),
            Ease::Hold => {
                if x >= 1.0 {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
}

/// A key's curve: an ease, or the part `[a, b]` of one (what a split leaves on each side, so
/// both halves follow the original curve exactly).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Curve {
    #[serde(default, skip_serializing_if = "Ease::is_linear")]
    pub ease: Ease,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<(f64, f64)>,
}

impl Curve {
    pub fn of(ease: Ease) -> Curve {
        Curve { ease, span: None }
    }

    pub fn is_linear(&self) -> bool {
        self.ease == Ease::Linear
    }

    /// Progress of the value (0 at this key, 1 at the next) at progress `u` of the time.
    pub fn at(self, u: f64) -> f64 {
        let u = u.clamp(0.0, 1.0);
        match self.ease {
            Ease::Linear => u,
            Ease::Hold => {
                if u >= 1.0 {
                    1.0
                } else {
                    0.0
                }
            }
            e => {
                let (a, b) = self.span.unwrap_or((0.0, 1.0));
                let (fa, fb) = (e.f(a), e.f(b));
                if (fb - fa).abs() < 1e-12 {
                    u
                } else {
                    (e.f(a + (b - a) * u) - fa) / (fb - fa)
                }
            }
        }
    }

    /// The curve between progress `u0` and `u1` of this one, rescaled to `[0, 1]`.
    pub fn part(self, u0: f64, u1: f64) -> Curve {
        match self.ease {
            Ease::Linear | Ease::Hold => Curve::of(self.ease),
            e => {
                let (a, b) = self.span.unwrap_or((0.0, 1.0));
                let span = (a + (b - a) * u0, a + (b - a) * u1);
                Curve {
                    ease: e,
                    span: (span != (0.0, 1.0)).then_some(span),
                }
            }
        }
    }
}

/// The value of keys at time `t`: each key's curve to the next, held before the first and
/// after the last; `None` without keys.
pub fn key_value(keys: &[Key], t: Time) -> Option<f64> {
    let (first, last) = (keys.first()?, keys.last()?);
    if t <= first.at {
        return Some(first.v);
    }
    if t >= last.at {
        return Some(last.v);
    }
    let i = keys.iter().position(|k| k.at > t)?;
    let (a, b) = (keys[i - 1], keys[i]);
    let u = (t.0 - a.at.0) as f64 / ((b.at.0 - a.at.0) as f64).max(1.0);
    Some(a.v + (b.v - a.v) * a.curve.at(u))
}

/// Keyframes of a clip. Between keys a value follows the earlier key's curve (linear unless
/// eased); before the first key it holds the first value, after the last key the last value. A list with keys overrides the
/// clip's constant value (volume: its gain; scale/pos/opacity: its transform's).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Keys {
    /// Gain in dB.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volume: Vec<Key>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scale: Vec<Key>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pos: Vec<PosKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opacity: Vec<Key>,
}

impl Keys {
    pub fn is_empty(&self) -> bool {
        self.volume.is_empty() && !self.animates_picture()
    }

    /// True when scale, position or opacity is keyframed.
    pub fn animates_picture(&self) -> bool {
        !(self.scale.is_empty() && self.pos.is_empty() && self.opacity.is_empty())
    }

    /// Every picture key time, sorted and deduplicated.
    pub fn picture_times(&self) -> Vec<Time> {
        let mut t: Vec<Time> = self
            .scale
            .iter()
            .chain(&self.opacity)
            .map(|k| k.at)
            .chain(self.pos.iter().map(|k| k.at))
            .collect();
        t.sort();
        t.dedup();
        t
    }
}

impl Keys {
    /// The keys after moving the clip's start by `d` of timeline time (a head trim), so they
    /// stay with the material: later starts drop the keys before it (keeping the value
    /// there), earlier starts move every key later.
    pub fn shifted(&self, d: Time) -> Keys {
        if d.0 > 0 {
            return self.split(d).1;
        }
        let back = Time(-d.0);
        let mut k = self.clone();
        for key in k
            .volume
            .iter_mut()
            .chain(&mut k.scale)
            .chain(&mut k.opacity)
        {
            key.at = key.at.saturating_add(back);
        }
        for key in &mut k.pos {
            key.at = key.at.saturating_add(back);
        }
        k
    }

    /// Split at clip-local time `cut`: the keys before it (plus the value at `cut`, so the
    /// first part's curve is unchanged) and the keys after it shifted to start at 0 (with the
    /// value at `cut` as their first key).
    pub fn split(&self, cut: Time) -> (Keys, Keys) {
        fn part(keys: &[Key], cut: Time) -> (Vec<Key>, Vec<Key>) {
            if keys.is_empty() {
                return (Vec::new(), Vec::new());
            }
            let at_cut = key_value(keys, cut).unwrap_or(0.0);
            // The segment the cut falls in: its curve is split at the cut's progress.
            let j = keys.iter().position(|k| k.at > cut);
            let inside = j.filter(|&j| j > 0).map(|j| {
                let (k0, k1) = (keys[j - 1], keys[j]);
                let s = (cut.0 - k0.at.0) as f64 / ((k1.at.0 - k0.at.0) as f64).max(1.0);
                (j - 1, s)
            });
            let mut a: Vec<Key> = keys.iter().filter(|k| k.at < cut).copied().collect();
            if let (Some((i, s)), Some(last)) = (inside, a.last_mut())
                && keys[i].at < cut
            {
                last.curve = keys[i].curve.part(0.0, s);
            }
            if keys.iter().any(|k| k.at >= cut) {
                a.push(Key::new(cut, at_cut));
            }
            let mut b = vec![Key {
                at: Time::ZERO,
                v: at_cut,
                curve: inside.map_or(Curve::default(), |(i, s)| keys[i].curve.part(s, 1.0)),
            }];
            b.extend(keys.iter().filter(|k| k.at > cut).map(|k| Key {
                at: k.at.saturating_sub(cut),
                ..*k
            }));
            (a, b)
        }
        let (va, vb) = part(&self.volume, cut);
        let (sa, sb) = part(&self.scale, cut);
        let (oa, ob) = part(&self.opacity, cut);
        let xs: Vec<Key> = self.pos.iter().map(PosKey::x).collect();
        let ys: Vec<Key> = self.pos.iter().map(PosKey::y).collect();
        let ((xa, xb), (ya, yb)) = (part(&xs, cut), part(&ys, cut));
        let pos = |x: Vec<Key>, y: Vec<Key>| -> Vec<PosKey> {
            x.iter()
                .zip(y)
                .map(|(x, y)| PosKey {
                    at: x.at,
                    x: x.v,
                    y: y.v,
                    curve: x.curve,
                })
                .collect()
        };
        (
            Keys {
                volume: va,
                scale: sa,
                pos: pos(xa, ya),
                opacity: oa,
            },
            Keys {
                volume: vb,
                scale: sb,
                pos: pos(xb, yb),
                opacity: ob,
            },
        )
    }
}

/// Linear interpolation of `(at, value)` points at time `t` (held before the first and after
/// the last point); `None` without points.
pub fn interpolate(points: &[(Time, f64)], t: Time) -> Option<f64> {
    let (first, last) = (points.first()?, points.last()?);
    if t <= first.0 {
        return Some(first.1);
    }
    if t >= last.0 {
        return Some(last.1);
    }
    let i = points.iter().position(|p| p.0 > t)?;
    let (a, b) = (points[i - 1], points[i]);
    let span = (b.0.0 - a.0.0) as f64;
    Some(a.1 + (b.1 - a.1) * (t.0 - a.0.0) as f64 / span.max(1.0))
}

/// Where an overlay clip's picture goes. The source (after `crop`) is fitted into the frame
/// keeping its aspect ratio, multiplied by `scale`, and centred at (`x`, `y`) fractions of
/// the frame, so previews and exports show the same composition.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    /// Size relative to the source fitted into the frame (1 = fitted).
    pub scale: f64,
    /// Centre of the picture as fractions of the frame width and height.
    pub x: f64,
    pub y: f64,
    /// 0 = invisible, 1 = opaque.
    pub opacity: f64,
    /// Fractions of the source cut from its left, top, right and bottom edges.
    pub crop: [f64; 4],
}

impl Default for Transform {
    fn default() -> Self {
        Transform {
            scale: 1.0,
            x: 0.5,
            y: 0.5,
            opacity: 1.0,
            crop: [0.0; 4],
        }
    }
}

/// An overlay picture in pixels: the crop rectangle in the source and the scaled picture's
/// size and top-left position in the frame (may lie partly or wholly outside it). All values
/// are even, so 4:2:0 chroma stays aligned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayRect {
    pub crop: (u32, u32, u32, u32),
    pub w: u32,
    pub h: u32,
    pub x: i64,
    pub y: i64,
}

impl OverlayRect {
    /// True when at least part of the picture lies inside the frame.
    pub fn visible_in(&self, (fw, fh): (u32, u32)) -> bool {
        self.x < fw as i64
            && self.y < fh as i64
            && self.x + self.w as i64 > 0
            && self.y + self.h as i64 > 0
    }

    /// True when the picture lies wholly inside the frame.
    pub fn inside(&self, (fw, fh): (u32, u32)) -> bool {
        self.x >= 0
            && self.y >= 0
            && self.x + self.w as i64 <= fw as i64
            && self.y + self.h as i64 <= fh as i64
    }
}

/// Round to the nearest even number (half away from zero).
fn even(v: f64) -> i64 {
    ((v / 2.0).round() * 2.0) as i64
}

impl Transform {
    /// Pixel geometry for a source of display size `src` in a frame of size `frame`, or
    /// `None` for an empty source or crop (validation reports invalid transforms).
    pub fn rect(&self, (sw, sh): (u32, u32), (fw, fh): (u32, u32)) -> Option<OverlayRect> {
        let [l, t, r, b] = self.crop;
        if sw == 0 || sh == 0 || fw == 0 || fh == 0 || self.scale.is_nan() || self.scale <= 0.0 {
            return None;
        }
        let (swf, shf) = (sw as f64, sh as f64);
        let cx = even(swf * l).clamp(0, sw as i64 - 2);
        let cy = even(shf * t).clamp(0, sh as i64 - 2);
        let cw = even(swf * (1.0 - l - r)).clamp(2, sw as i64 - cx);
        let ch = even(shf * (1.0 - t - b)).clamp(2, sh as i64 - cy);
        let f = (fw as f64 / cw as f64).min(fh as f64 / ch as f64) * self.scale;
        let w = even(cw as f64 * f).max(2);
        let h = even(ch as f64 * f).max(2);
        Some(OverlayRect {
            crop: (cx as u32, cy as u32, cw as u32, ch as u32),
            w: w as u32,
            h: h as u32,
            x: even(self.x * fw as f64 - w as f64 / 2.0),
            y: even(self.y * fh as f64 - h as f64 / 2.0),
        })
    }
}

impl Clip {
    pub fn new(
        id: impl Into<String>,
        asset: impl Into<String>,
        src_in: Time,
        src_out: Time,
    ) -> Clip {
        Clip {
            id: id.into(),
            asset: asset.into(),
            src_in,
            src_out,
            gain_db: 0.0,
            mute: false,
            fade_in: Time::ZERO,
            fade_out: Time::ZERO,
            transform: None,
            speed: Speed::ONE,
            keys: Box::default(),
            look: None,
            duck: None,
            level: None,
            fx: Vec::new(),
        }
    }

    /// Split after `frames` timeline frames into two clips covering the same source: the first
    /// keeps the fade-in, the second the fade-out; speed, gain, mute and transform are kept;
    /// keyframes are split so both parts play the same curves, and effects keep the clock of the
    /// whole clip (`EffectPart`). `None` unless `0 < frames < self.frames(fps)`.
    pub fn split(&self, frames: i64, fps: Rate, ids: (&str, &str)) -> Option<(Clip, Clip)> {
        let total = self.frames(fps);
        if frames <= 0 || frames >= total {
            return None;
        }
        let cut = fps.frames_to_time(frames);
        let mid = self.src_in.saturating_add(self.speed.src(cut));
        let (ka, kb) = self.keys.split(cut);
        let mut a = self.clone();
        a.id = ids.0.to_string();
        a.src_out = mid;
        a.fade_out = Time::ZERO;
        a.keys = Box::new(ka);
        let mut b = self.clone();
        b.id = ids.1.to_string();
        b.src_in = mid;
        b.fade_in = Time::ZERO;
        b.keys = Box::new(kb);
        // A part of a part stays on the clock of the first whole clip.
        let whole = EffectPart {
            offset: Time::ZERO,
            total: fps.frames_to_time(total),
        };
        for (ua, ub) in a.fx.iter_mut().zip(&mut b.fx) {
            let part = ua.part.unwrap_or(whole);
            ua.part = Some(part);
            ub.part = Some(EffectPart {
                offset: part.offset.saturating_add(cut),
                total: part.total,
            });
        }
        Some((a, b))
    }

    /// Start the effects' clock again at the clip's first frame and run it over the clip's own
    /// length. A trim, roll, slip or speed change does this: an effect belongs to the clip, not
    /// to the material (a split keeps the clock instead).
    pub fn restart_effects(&mut self) {
        for u in &mut self.fx {
            u.part = None;
        }
    }

    /// The clip's transform at clip-local timeline time `t` (keyframes applied); `None` when
    /// it has neither a transform nor picture keys.
    pub fn transform_at(&self, t: Time) -> Option<Transform> {
        if self.transform.is_none() && !self.keys.animates_picture() {
            return None;
        }
        let mut tr = self.transform.unwrap_or_default();
        if let Some(v) = key_value(&self.keys.scale, t) {
            tr.scale = v;
        }
        if let Some(v) = key_value(&self.keys.opacity, t) {
            tr.opacity = v;
        }
        let xs: Vec<Key> = self.keys.pos.iter().map(PosKey::x).collect();
        let ys: Vec<Key> = self.keys.pos.iter().map(PosKey::y).collect();
        if let (Some(x), Some(y)) = (key_value(&xs, t), key_value(&ys, t)) {
            tr.x = x;
            tr.y = y;
        }
        Some(tr)
    }

    pub fn src_len(&self) -> Time {
        self.src_out.saturating_sub(self.src_in)
    }

    /// Timeline length in whole frames: `round(src_len / speed · fps)`, ties to even, in exact
    /// integer arithmetic.
    pub fn frames(&self, fps: Rate) -> i64 {
        div_round(
            self.src_len().0 as i128 * self.speed.den as i128 * fps.num as i128,
            FLICKS as i128 * fps.den as i128 * self.speed.num.max(1) as i128,
        ) as i64
    }

    /// Exact timeline length of the source range (audio items, which are not frame-quantized).
    pub fn timeline_len(&self) -> Time {
        self.speed.timeline(self.src_len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    /// Video with linked source audio.
    Video,
    /// Positioned audio-only items (music, ambience).
    Audio,
    /// Positioned text titles drawn over the picture.
    Text,
}

/// Id of the first music/ambience track (V1's linked source audio is A1); positioned audio
/// tracks are `A2` ..= `A{MAX_AUDIO_TRACK}`, mixed together.
pub const AUDIO_TRACK: &str = "A2";
pub const MAX_AUDIO_TRACK: u32 = 9;

/// The number of a positioned audio track id (`"A3"` -> 3), or `None` for other ids.
pub fn audio_track_number(id: &str) -> Option<u32> {
    let n: u32 = id.strip_prefix('A')?.parse().ok()?;
    (2..=MAX_AUDIO_TRACK).contains(&n).then_some(n)
}
/// Overlay video tracks are `V2` ..= `V{MAX_VIDEO_TRACK}`, drawn in that order over V1.
pub const MAX_VIDEO_TRACK: u32 = 9;

/// The number of an overlay video track id (`"V2"` -> 2), or `None` for V1 and other ids.
pub fn overlay_track_number(id: &str) -> Option<u32> {
    let n: u32 = id.strip_prefix('V')?.parse().ok()?;
    (2..=MAX_VIDEO_TRACK).contains(&n).then_some(n)
}
/// Id of the title track.
pub const TEXT_TRACK: &str = "T1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub tracks: Vec<Track>,
}

impl Default for Timeline {
    fn default() -> Self {
        Timeline {
            tracks: vec![Track {
                id: "V1".into(),
                kind: TrackKind::Video,
                items: Vec::new(),
            }],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub kind: TrackKind,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Item {
    Clip {
        clip: String,
    },
    Gap {
        duration: Time,
    },
    /// A clip positioned at timeline time `at` (audio and overlay video tracks).
    Placed {
        clip: String,
        at: Time,
    },
    /// A transition between the neighbouring V1 clips, overlapping them by `duration`.
    Transition {
        kind: TransitionKind,
        duration: Time,
    },
    /// A title shown from timeline time `at` (text tracks only).
    Title {
        title: String,
        at: Time,
    },
    /// A nested sequence played in place (V1 and other sequences).
    Sequence {
        sequence: String,
    },
}

/// Sequences nest at most this deep.
pub const MAX_SEQUENCE_DEPTH: usize = 8;

/// Where a title's text box sits in the frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitlePos {
    Center,
    /// Top edge at 8 % of the frame height (inside the 90 % title-safe area).
    Top,
    /// Bottom edge at 92 % of the frame height.
    Bottom,
    /// Center of the text box at these fractions of the frame width and height.
    At {
        x: f64,
        y: f64,
    },
}

/// A text title. Sizes are fractions of the frame height, so previews and exports match.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Title {
    pub id: String,
    pub text: String,
    pub dur: Time,
    pub pos: TitlePos,
    #[serde(flatten)]
    pub style: crate::text::TextStyle,
    #[serde(default)]
    pub fade_in: Time,
    #[serde(default)]
    pub fade_out: Time,
}

/// A labelled point in timeline time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub at: Time,
    pub label: String,
}

/// An overlay video item resolved to timeline frames: it shows the clip from `src_in` over
/// `[start, start + frames)`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedOverlay {
    pub track: String,
    pub index: usize,
    pub clip: String,
    pub asset: String,
    pub start: i64,
    pub frames: i64,
    pub src_in: Time,
    pub speed: Speed,
}

impl PlacedOverlay {
    pub fn end(&self) -> i64 {
        self.start + self.frames
    }
}

/// A title item resolved to timeline frames.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedTitle {
    pub index: usize,
    pub title: String,
    pub start: i64,
    pub frames: i64,
}

/// How the picture passes from one V1 clip to the next over their overlap; the sound always
/// crossfades linearly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    /// Cross-dissolve: a linear blend.
    Dissolve,
    /// Dip to black or white: out to the colour, then in from it.
    DipBlack,
    DipWhite,
    /// Wipe: a straight edge travels in the named direction, revealing the incoming clip.
    WipeLeft,
    WipeRight,
    WipeUp,
    WipeDown,
    /// Slide: the incoming clip pushes the outgoing one out in the named direction.
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
}

impl TransitionKind {
    pub const ALL: [TransitionKind; 11] = [
        TransitionKind::Dissolve,
        TransitionKind::DipBlack,
        TransitionKind::DipWhite,
        TransitionKind::WipeLeft,
        TransitionKind::WipeRight,
        TransitionKind::WipeUp,
        TransitionKind::WipeDown,
        TransitionKind::SlideLeft,
        TransitionKind::SlideRight,
        TransitionKind::SlideUp,
        TransitionKind::SlideDown,
    ];

    pub fn name(self) -> &'static str {
        match self {
            TransitionKind::Dissolve => "dissolve",
            TransitionKind::DipBlack => "dip_black",
            TransitionKind::DipWhite => "dip_white",
            TransitionKind::WipeLeft => "wipe_left",
            TransitionKind::WipeRight => "wipe_right",
            TransitionKind::WipeUp => "wipe_up",
            TransitionKind::WipeDown => "wipe_down",
            TransitionKind::SlideLeft => "slide_left",
            TransitionKind::SlideRight => "slide_right",
            TransitionKind::SlideUp => "slide_up",
            TransitionKind::SlideDown => "slide_down",
        }
    }

    pub fn parse(name: &str) -> Option<TransitionKind> {
        TransitionKind::ALL.into_iter().find(|k| k.name() == name)
    }

    /// The colour a dip passes through.
    pub fn dip(self) -> Option<&'static str> {
        match self {
            TransitionKind::DipBlack => Some("black"),
            TransitionKind::DipWhite => Some("white"),
            _ => None,
        }
    }

    /// The FFmpeg `xfade` transition that draws it. Dips are not drawn by `xfade` (its
    /// `fadeblack` reaches black after a fifth of the span and fades in over the rest): the
    /// outgoing clip fades to the colour over the first half, the incoming one from it over
    /// the second.
    pub fn xfade(self) -> &'static str {
        match self {
            TransitionKind::Dissolve | TransitionKind::DipBlack | TransitionKind::DipWhite => {
                "fade"
            }
            TransitionKind::WipeLeft => "wipeleft",
            TransitionKind::WipeRight => "wiperight",
            TransitionKind::WipeUp => "wipeup",
            TransitionKind::WipeDown => "wipedown",
            TransitionKind::SlideLeft => "slideleft",
            TransitionKind::SlideRight => "slideright",
            TransitionKind::SlideUp => "slideup",
            TransitionKind::SlideDown => "slidedown",
        }
    }
}

/// A persistent, timestamped observation about source media.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: String,
    pub asset: String,
    pub start: Time,
    pub end: Time,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Only present when the analysis method produced one; agents may omit it.
    pub confidence: Option<f64>,
    /// How the annotation was produced, e.g. `agent`, `shot-detect`.
    pub method: String,
    /// Model identity when an AI model produced or assisted the annotation.
    pub model: Option<String>,
    /// Source times of frames that support the annotation.
    #[serde(default)]
    pub evidence: Vec<Time>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum Scalar {
    Time(Time),
    Number(f64),
    Text(String),
}

/// A timeline item resolved to absolute frame positions.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub index: usize,
    pub start: i64,
    pub frames: i64,
    pub kind: PlacedKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlacedKind {
    Clip {
        clip: String,
        asset: String,
        src_in: Time,
        /// Effective (frame-quantized) source out point.
        src_out: Time,
        speed: Speed,
    },
    Gap,
    /// The overlap of two clips: `start..end` is shown by both `from` and `to`.
    Transition {
        kind: TransitionKind,
        from: String,
        to: String,
    },
}

/// An audio-track item resolved to exact timeline times: it plays the clip's source range
/// `[src_in, src_out)` over `[start, end)` (`end - start = (src_out - src_in) / speed`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedAudio {
    pub track: String,
    pub index: usize,
    pub clip: String,
    pub asset: String,
    pub start: Time,
    pub end: Time,
    pub src_in: Time,
    pub src_out: Time,
}

impl Placed {
    pub fn end(&self) -> i64 {
        self.start + self.frames
    }

    pub fn label(&self) -> &str {
        match &self.kind {
            PlacedKind::Clip { clip, .. } => clip,
            PlacedKind::Gap => "gap",
            PlacedKind::Transition { kind, .. } => kind.name(),
        }
    }
}

impl Project {
    pub fn new(name: impl Into<String>) -> Project {
        Project {
            format: PROJECT_FORMAT.into(),
            // Nothing in it needs version 2 yet (`format_version`).
            version: 1,
            name: name.into(),
            settings: Settings::default(),
            assets: BTreeMap::new(),
            clips: BTreeMap::new(),
            timeline: Timeline::default(),
            annotations: BTreeMap::new(),
            titles: BTreeMap::new(),
            subtitles: None,
            markers: Vec::new(),
            sequences: BTreeMap::new(),
            effects: BTreeMap::new(),
            values: BTreeMap::new(),
            anchors: BTreeMap::new(),
            counters: Counters::default(),
            saved_rev: 0,
        }
    }

    /// Timeline time of the start (or end) of a clip's first placement on V1.
    pub fn clip_edge(&self, clip: &str, end: bool) -> Option<Time> {
        let fps = self.settings.fps;
        self.layout()
            .iter()
            .find(|x| matches!(&x.kind, PlacedKind::Clip { clip: c, .. } if c == clip))
            .map(|x| fps.frames_to_time(if end { x.end() } else { x.start }))
    }

    /// Move every anchored item to where its V1 clip is now (anchors of items that no longer
    /// exist are dropped). An anchor whose clip is not on V1 leaves its item where it was;
    /// lint reports it (`ANCHOR_LOST`).
    pub fn follow_anchors(&mut self) {
        if self.anchors.is_empty() {
            return;
        }
        let fps = self.settings.fps;
        let mut edges: BTreeMap<String, (Time, Time)> = BTreeMap::new();
        for x in self.layout() {
            if let PlacedKind::Clip { clip, .. } = &x.kind {
                edges
                    .entry(clip.clone())
                    .or_insert((fps.frames_to_time(x.start), fps.frames_to_time(x.end())));
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for track in &mut self.timeline.tracks {
            for item in &mut track.items {
                let (id, at) = match item {
                    Item::Placed { clip, at } => (clip.as_str(), at),
                    Item::Title { title, at } => (title.as_str(), at),
                    _ => continue,
                };
                let Some(a) = self.anchors.get(id) else {
                    continue;
                };
                seen.insert(id.to_string());
                if let Some(&(s, e)) = edges.get(&a.clip) {
                    *at = (if a.end { e } else { s })
                        .saturating_add(a.offset)
                        .max(Time::ZERO);
                }
            }
            track.items.sort_by(|x, y| match (x, y) {
                (Item::Placed { clip: c1, at: a1 }, Item::Placed { clip: c2, at: a2 }) => {
                    a1.cmp(a2).then_with(|| c1.cmp(c2))
                }
                (Item::Title { title: t1, at: a1 }, Item::Title { title: t2, at: a2 }) => {
                    a1.cmp(a2).then_with(|| t1.cmp(t2))
                }
                _ => std::cmp::Ordering::Equal,
            });
        }
        self.anchors.retain(|id, _| seen.contains(id));
    }

    pub fn main_track(&self) -> &Track {
        &self.timeline.tracks[0]
    }

    /// The project with its edit cleared — clips, tracks, titles, subtitles, markers,
    /// sequences, effects, drawings, script values, lint policy, loudness target and frame
    /// look — keeping its name, frame rate, size, sample rate, imported assets and annotations:
    /// what a script that builds the whole edit starts from, so running it again gives the same
    /// project (drawings are numbered from `d1` again).
    pub fn without_edit(&self) -> Project {
        let mut p = self.clone();
        p.clips.clear();
        p.timeline = Timeline::default();
        p.titles.clear();
        p.subtitles = None;
        p.markers.clear();
        p.sequences.clear();
        p.effects.clear();
        p.assets.retain(|_, a| !a.is_drawn());
        p.counters.drawing = 0;
        p.values.clear();
        p.anchors.clear();
        p.settings = Settings {
            fps: p.settings.fps,
            width: p.settings.width,
            height: p.settings.height,
            sample_rate: p.settings.sample_rate,
            ..Settings::default()
        };
        p.version = p.format_version();
        p
    }

    /// Remove drawn assets that no clip uses, and give the others the size, rate and frame
    /// count of the settings, which a script may change after drawing. Run after every edit
    /// that may make or drop drawings, like `follow_anchors`. Also sets `version`.
    pub fn settle_drawings(&mut self) {
        let used: BTreeSet<&str> = self.clips.values().map(|c| c.asset.as_str()).collect();
        let unused: Vec<String> = (self.assets.iter())
            .filter(|(id, a)| a.is_drawn() && !used.contains(id.as_str()))
            .map(|(id, _)| id.clone())
            .collect();
        for id in unused {
            self.assets.remove(&id);
        }
        let s = &self.settings;
        for a in self.assets.values_mut().filter(|a| a.is_drawn()) {
            a.media = drawn_media(s, a.media.duration);
        }
        self.version = self.format_version();
    }

    /// True when Cinecut computes the clip's picture before the render: its source is drawn or
    /// it has effects (`plan::Paint`).
    pub fn is_painted(&self, clip: &Clip) -> bool {
        !clip.fx.is_empty() || self.assets.get(&clip.asset).is_some_and(Asset::is_drawn)
    }

    /// Display size of a clip's own picture: the frame for a drawing, otherwise the source's.
    /// With its transform it says where the picture lands, with effects or without (`plan::Paint`
    /// crops it and fits it into the canvas the same way).
    pub fn source_size(&self, clip: &Clip) -> Option<(u32, u32)> {
        let a = self.assets.get(&clip.asset)?;
        if a.is_drawn() {
            return Some((self.settings.width, self.settings.height));
        }
        let v = a.media.video.as_ref()?;
        Some((v.display_width, v.display_height))
    }

    /// The format version the project is written with: 2 when it has a drawing or an effect,
    /// otherwise 1, so files without them stay byte for byte what 0.5.0 wrote.
    pub fn format_version(&self) -> u32 {
        let v2 = !self.effects.is_empty()
            || self.assets.values().any(Asset::is_drawn)
            || self.clips.values().any(|c| !c.fx.is_empty());
        if v2 { 2 } else { 1 }
    }

    /// The project as `to_json` writes it (`keep_rev`) or as `content_id` sees it: with its
    /// format version, and without the session revision for the content id.
    fn as_written(&self, keep_rev: bool) -> Cow<'_, Project> {
        let version = self.format_version();
        if self.version == version && (keep_rev || self.saved_rev == 0) {
            return Cow::Borrowed(self);
        }
        let mut c = self.clone();
        c.version = version;
        if !keep_rev {
            c.saved_rev = 0;
        }
        Cow::Owned(c)
    }

    pub fn main_track_mut(&mut self) -> &mut Track {
        &mut self.timeline.tracks[0]
    }

    /// The music/ambience track, when it exists.
    pub fn audio_track(&self) -> Option<&Track> {
        self.timeline.tracks.iter().find(|t| t.id == AUDIO_TRACK)
    }

    /// The first music/ambience track (A2), created on first use.
    pub fn audio_track_mut(&mut self) -> &mut Track {
        self.audio_track_id_mut(AUDIO_TRACK)
    }

    /// The audio track `id` (`A2`..`A9`), created on first use after the video tracks and the
    /// audio tracks with lower numbers, so audio tracks stay in order.
    pub fn audio_track_id_mut(&mut self, id: &str) -> &mut Track {
        let n = audio_track_number(id).unwrap_or(2);
        let tracks = &mut self.timeline.tracks;
        let i = match tracks.iter().position(|t| t.id == id) {
            Some(i) => i,
            None => {
                let at = tracks
                    .iter()
                    .take_while(|t| {
                        t.kind == TrackKind::Video
                            || (t.kind == TrackKind::Audio
                                && audio_track_number(&t.id).is_some_and(|m| m < n))
                    })
                    .count();
                tracks.insert(
                    at,
                    Track {
                        id: id.to_string(),
                        kind: TrackKind::Audio,
                        items: Vec::new(),
                    },
                );
                at
            }
        };
        &mut tracks[i]
    }

    /// Remove tracks other than V1 that have no items, so adding and removing music, titles
    /// or overlays returns the project to an identical state (and identical content id).
    pub fn prune_empty_tracks(&mut self) {
        let mut i = 0;
        self.timeline.tracks.retain(|t| {
            i += 1;
            i == 1 || !t.items.is_empty()
        });
    }

    /// The overlay video track `id` (`V2`..`V9`), created on first use right after the video
    /// tracks with lower numbers, so video tracks stay in drawing order.
    pub fn overlay_track_mut(&mut self, id: &str) -> &mut Track {
        let n = overlay_track_number(id).unwrap_or(2);
        let tracks = &mut self.timeline.tracks;
        let i = match tracks.iter().position(|t| t.id == id) {
            Some(i) => i,
            None => {
                let at = 1 + tracks
                    .iter()
                    .skip(1)
                    .take_while(|t| {
                        t.kind == TrackKind::Video
                            && overlay_track_number(&t.id).is_some_and(|m| m < n)
                    })
                    .count();
                tracks.insert(
                    at,
                    Track {
                        id: id.to_string(),
                        kind: TrackKind::Video,
                        items: Vec::new(),
                    },
                );
                at
            }
        };
        &mut tracks[i]
    }

    /// Overlay items resolved to frames (start at the frame nearest to `at`, the clip's frame
    /// count), in drawing order: by track number, then position. Unknown clips are skipped.
    pub fn overlay_layout(&self) -> Vec<PlacedOverlay> {
        let fps = self.settings.fps;
        let mut tracks: Vec<(u32, &Track)> = self
            .timeline
            .tracks
            .iter()
            .skip(1)
            .filter(|t| t.kind == TrackKind::Video)
            .filter_map(|t| overlay_track_number(&t.id).map(|n| (n, t)))
            .collect();
        tracks.sort_by_key(|(n, _)| *n);
        let mut out = Vec::new();
        for (_, track) in tracks {
            let mut items = Vec::new();
            for (index, item) in track.items.iter().enumerate() {
                let Item::Placed { clip, at } = item else {
                    continue;
                };
                let Some(c) = self.clips.get(clip) else {
                    continue;
                };
                items.push(PlacedOverlay {
                    track: track.id.clone(),
                    index,
                    clip: c.id.clone(),
                    asset: c.asset.clone(),
                    start: fps.time_to_frames_round(*at),
                    frames: c.frames(fps).max(0),
                    src_in: c.src_in,
                    speed: c.speed,
                });
            }
            items.sort_by_key(|x| (x.start, x.index));
            out.extend(items);
        }
        out
    }

    /// The title track, created on first use.
    pub fn text_track_mut(&mut self) -> &mut Track {
        let i = match self.timeline.tracks.iter().position(|t| t.id == TEXT_TRACK) {
            Some(i) => i,
            None => {
                self.timeline.tracks.push(Track {
                    id: TEXT_TRACK.into(),
                    kind: TrackKind::Text,
                    items: Vec::new(),
                });
                self.timeline.tracks.len() - 1
            }
        };
        &mut self.timeline.tracks[i]
    }

    /// Titles resolved to frames (start rounded to the nearest frame, length likewise), in
    /// track order (later items draw on top).
    pub fn title_layout(&self) -> Vec<PlacedTitle> {
        let fps = self.settings.fps;
        let mut out = Vec::new();
        for track in self
            .timeline
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Text)
        {
            for (index, item) in track.items.iter().enumerate() {
                let Item::Title { title, at } = item else {
                    continue;
                };
                let Some(t) = self.titles.get(title) else {
                    continue;
                };
                out.push(PlacedTitle {
                    index,
                    title: t.id.clone(),
                    start: fps.time_to_frames_round(*at),
                    frames: fps.time_to_frames_round(t.dur).max(0),
                });
            }
        }
        out
    }

    /// Resolve the positioned items of every audio track (in track order, then position).
    /// Items whose clip is unknown are skipped (validation reports them).
    pub fn audio_layout(&self) -> Vec<PlacedAudio> {
        let mut out = Vec::new();
        for track in self
            .timeline
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Audio)
        {
            for (index, item) in track.items.iter().enumerate() {
                let Item::Placed { clip, at } = item else {
                    continue;
                };
                let Some(c) = self.clips.get(clip) else {
                    continue;
                };
                out.push(PlacedAudio {
                    track: track.id.clone(),
                    index,
                    clip: c.id.clone(),
                    asset: c.asset.clone(),
                    start: *at,
                    end: at.saturating_add(c.timeline_len()),
                    src_in: c.src_in,
                    src_out: c.src_out,
                });
            }
        }
        out
    }

    /// Resolve the main track into absolute frame positions. Unknown clips are skipped
    /// (validation reports them). A transition is placed over the overlap of its neighbours
    /// and moves the next clip back by its length; a transition that does not sit between
    /// two known clips is ignored here (validation reports it).
    pub fn layout(&self) -> Vec<Placed> {
        let fps = self.settings.fps;
        let flat = self.v1_flat();
        let items: Vec<&Item> = flat.iter().map(|(_, it)| it).collect();
        let mut out: Vec<Placed> = Vec::new();
        let mut cursor: i64 = 0;
        // Flat position of the last placed item (a dissolve needs the clip right before it).
        let mut last_pos: Option<usize> = None;
        for (j, (index, item)) in flat.iter().enumerate() {
            let index = *index;
            match item {
                Item::Clip { clip } => {
                    let Some(c) = self.clips.get(clip) else {
                        continue;
                    };
                    let frames = c.frames(fps).max(0);
                    out.push(Placed {
                        index,
                        start: cursor,
                        frames,
                        kind: PlacedKind::Clip {
                            clip: c.id.clone(),
                            asset: c.asset.clone(),
                            src_in: c.src_in,
                            src_out: c
                                .src_in
                                .saturating_add(c.speed.src(fps.frames_to_time(frames))),
                            speed: c.speed,
                        },
                    });
                    cursor = cursor.saturating_add(frames);
                    last_pos = Some(j);
                }
                Item::Gap { duration } => {
                    let frames = fps.time_to_frames_round(*duration).max(0);
                    out.push(Placed {
                        index,
                        start: cursor,
                        frames,
                        kind: PlacedKind::Gap,
                    });
                    cursor = cursor.saturating_add(frames);
                    last_pos = Some(j);
                }
                // Positioned items belong to audio/text tracks; validation reports them on V1.
                // Sequences are already expanded.
                Item::Placed { .. } | Item::Title { .. } | Item::Sequence { .. } => {}
                Item::Transition { kind, duration } => {
                    let prev = match (j.checked_sub(1).map(|i| items[i]), out.last()) {
                        (Some(Item::Clip { .. }), Some(p))
                            if last_pos.map(|l| l + 1) == Some(j) =>
                        {
                            match &p.kind {
                                PlacedKind::Clip { clip, .. } => Some((clip.clone(), p.frames)),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    let next = match items.get(j + 1).copied() {
                        Some(Item::Clip { clip }) => self
                            .clips
                            .get(clip)
                            .map(|c| (c.id.clone(), c.frames(fps).max(0))),
                        _ => None,
                    };
                    let (Some((from, prev_frames)), Some((to, next_frames))) = (prev, next) else {
                        continue;
                    };
                    let frames = fps
                        .time_to_frames_round(*duration)
                        .min(prev_frames)
                        .min(next_frames)
                        .max(0);
                    if frames == 0 {
                        continue;
                    }
                    cursor = cursor.saturating_sub(frames);
                    out.push(Placed {
                        index,
                        start: cursor,
                        frames,
                        kind: PlacedKind::Transition {
                            kind: *kind,
                            from,
                            to,
                        },
                    });
                    last_pos = Some(j);
                }
            }
        }
        out
    }

    /// V1 with nested sequences expanded in place, each item paired with the index of the
    /// top-level V1 item it comes from. Unknown sequences, cycles and nesting deeper than
    /// `MAX_SEQUENCE_DEPTH` expand to nothing (validation reports them).
    pub fn v1_flat(&self) -> Vec<(usize, Item)> {
        fn expand(
            p: &Project,
            items: &[Item],
            top: Option<usize>,
            stack: &mut Vec<String>,
            out: &mut Vec<(usize, Item)>,
        ) {
            for (i, it) in items.iter().enumerate() {
                let index = top.unwrap_or(i);
                match it {
                    Item::Sequence { sequence } => {
                        if stack.len() >= MAX_SEQUENCE_DEPTH || stack.contains(sequence) {
                            continue;
                        }
                        let Some(inner) = p.sequences.get(sequence) else {
                            continue;
                        };
                        stack.push(sequence.clone());
                        expand(p, inner, Some(index), stack, out);
                        stack.pop();
                    }
                    other => out.push((index, other.clone())),
                }
            }
        }
        let mut out = Vec::new();
        expand(
            self,
            &self.main_track().items,
            None,
            &mut Vec::new(),
            &mut out,
        );
        out
    }

    /// Length in frames of sequence `name` played on its own.
    pub fn sequence_frames(&self, name: &str) -> i64 {
        let mut q = self.clone();
        q.main_track_mut().items = vec![Item::Sequence {
            sequence: name.to_string(),
        }];
        q.total_frames()
    }

    /// Remove every use of sequence `name` from V1 and other sequences (with the dissolves
    /// that touched it).
    pub fn remove_sequence_uses(&mut self, name: &str) {
        let hit = |items: &Vec<Item>| -> Vec<usize> {
            (0..items.len())
                .filter(|&i| matches!(&items[i], Item::Sequence { sequence } if sequence == name))
                .collect()
        };
        let v1 = hit(&self.main_track().items);
        self.remove_v1_items(&v1);
        for items in self.sequences.values_mut() {
            let h = hit(items);
            drop_with_transitions(items, &h);
        }
    }

    /// The sequences reachable from `name` (itself included) form a cycle or nest too deep.
    pub fn sequence_cycle(&self, name: &str) -> bool {
        fn walk(p: &Project, name: &str, stack: &mut Vec<String>) -> bool {
            if stack.iter().any(|s| s == name) || stack.len() >= MAX_SEQUENCE_DEPTH {
                return true;
            }
            let Some(items) = p.sequences.get(name) else {
                return false;
            };
            stack.push(name.to_string());
            let bad = items.iter().any(|it| match it {
                Item::Sequence { sequence } => walk(p, sequence, stack),
                _ => false,
            });
            stack.pop();
            bad
        }
        walk(self, name, &mut Vec::new())
    }

    pub fn total_frames(&self) -> i64 {
        self.layout().iter().map(|p| p.end()).max().unwrap_or(0)
    }

    pub fn duration(&self) -> Time {
        self.settings.fps.frames_to_time(self.total_frames())
    }

    /// Map a timeline frame to the item that shows it and, for clips, the source time.
    /// Frames inside a transition map to the transition (both clips are visible).
    pub fn locate(&self, frame: i64) -> Option<(Placed, Option<Time>)> {
        let fps = self.settings.fps;
        let layout = self.layout();
        let hit = |p: &&Placed| frame >= p.start && frame < p.end();
        layout
            .iter()
            .filter(|p| matches!(p.kind, PlacedKind::Transition { .. }))
            .find(hit)
            .or_else(|| layout.iter().find(hit))
            .cloned()
            .map(|p| {
                let src = match &p.kind {
                    PlacedKind::Clip { src_in, speed, .. } => {
                        Some(src_in.saturating_add(speed.src(fps.frames_to_time(frame - p.start))))
                    }
                    PlacedKind::Gap | PlacedKind::Transition { .. } => None,
                };
                (p, src)
            })
    }

    /// Remove every use of clip `id` from all tracks, together with the V1 transitions that
    /// touched a removed use (a dissolve needs both neighbours). Empty tracks are
    /// dropped. Returns the number of clip uses removed.
    pub fn remove_clip_uses(&mut self, id: &str) -> usize {
        let v1 = &self.main_track().items;
        let hits: Vec<usize> = (0..v1.len())
            .filter(|&i| matches!(&v1[i], Item::Clip { clip } if clip == id))
            .collect();
        self.remove_v1_items(&hits);
        for items in self.sequences.values_mut() {
            let inner: Vec<usize> = (0..items.len())
                .filter(|&i| matches!(&items[i], Item::Clip { clip } if clip == id))
                .collect();
            drop_with_transitions(items, &inner);
        }
        let mut placed = 0;
        for track in self.timeline.tracks.iter_mut().skip(1) {
            let before = track.items.len();
            track
                .items
                .retain(|i| !matches!(i, Item::Placed { clip, .. } if clip == id));
            placed += before - track.items.len();
        }
        self.prune_empty_tracks();
        hits.len() + placed
    }

    /// Remove the V1 items at `indices`; a removed clip takes its adjacent transitions with
    /// it. Returns the number of extra (transition) items removed.
    pub fn remove_v1_items(&mut self, indices: &[usize]) -> usize {
        drop_with_transitions(&mut self.main_track_mut().items, indices)
    }

    /// Stable 64-bit content identity of the project (FNV-1a over canonical JSON).
    /// Two states with identical content have identical ids, so artifacts rendered from
    /// one state remain valid after an undo/redo that returns to it.
    pub fn content_id(&self) -> String {
        let bytes = serde_json::to_vec(&*self.as_written(false)).unwrap_or_default();
        format!("{:016x}", fnv1a64(&bytes))
    }

    pub fn next_clip_id(&mut self) -> String {
        loop {
            self.counters.clip += 1;
            let id = format!("clip_{}", self.counters.clip);
            if !self.clips.contains_key(&id) {
                return id;
            }
        }
    }

    pub fn next_asset_id(&mut self) -> String {
        loop {
            self.counters.asset += 1;
            let id = format!("a{}", self.counters.asset);
            if !self.assets.contains_key(&id) {
                return id;
            }
        }
    }

    pub fn next_annotation_id(&mut self) -> String {
        loop {
            self.counters.annotation += 1;
            let id = format!("n{}", self.counters.annotation);
            if !self.annotations.contains_key(&id) {
                return id;
            }
        }
    }

    /// Id of a new drawn asset: `d1`, `d2`, …
    pub fn next_drawing_id(&mut self) -> String {
        loop {
            self.counters.drawing += 1;
            let id = format!("d{}", self.counters.drawing);
            if !self.assets.contains_key(&id) {
                return id;
            }
        }
    }

    /// The project file, with the format version its content needs (`format_version`).
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&*self.as_written(true)).unwrap_or_default()
    }

    /// Reads versions 1 and 2; `version` is then the one the content needs.
    pub fn from_json(text: &str) -> Result<Project, String> {
        let mut p: Project =
            serde_json::from_str(text).map_err(|e| format!("invalid project file: {e}"))?;
        if p.format != PROJECT_FORMAT {
            return Err(format!("not a cinecut project (format '{}')", p.format));
        }
        if p.version > PROJECT_VERSION {
            return Err(format!(
                "project format version {} is newer than this build supports ({PROJECT_VERSION})",
                p.version
            ));
        }
        if p.timeline.tracks.first().map(|t| t.kind) != Some(TrackKind::Video) {
            return Err("invalid project file: the first track must be the video track V1".into());
        }
        p.version = p.format_version();
        Ok(p)
    }
}

/// Remove the items at `indices`; a removed clip or sequence takes its adjacent transitions
/// with it. Returns the number of extra (transition) items removed.
fn drop_with_transitions(items: &mut Vec<Item>, indices: &[usize]) -> usize {
    let mut drop = vec![false; items.len()];
    for &i in indices.iter().filter(|&&i| i < items.len()) {
        drop[i] = true;
        if matches!(items[i], Item::Clip { .. } | Item::Sequence { .. }) {
            for j in [i.wrapping_sub(1), i + 1] {
                if matches!(items.get(j), Some(Item::Transition { .. })) {
                    drop[j] = true;
                }
            }
        }
    }
    let extra = drop.iter().filter(|d| **d).count() - indices.len().min(items.len());
    let mut k = 0;
    items.retain(|_| {
        k += 1;
        !drop[k - 1]
    });
    extra
}

/// 64-bit FNV-1a (non-cryptographic; used for content identity and cache keys).
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(id: &str, secs: i64) -> Asset {
        Asset {
            id: id.into(),
            path: format!("/media/{id}.mp4"),
            fingerprint: "f".into(),
            drawing: None,
            media: MediaInfo {
                container: "mov,mp4".into(),
                duration: Time::from_secs(secs),
                start: Time::ZERO,
                size_bytes: 1,
                bit_rate: None,
                video: Some(VideoInfo {
                    codec: "h264".into(),
                    width: 1280,
                    height: 720,
                    display_width: 1280,
                    display_height: 720,
                    rotation: 0,
                    rate: Rate::fps(30),
                    vfr: false,
                    duration: Some(Time::from_secs(secs)),
                    frames: None,
                    pix_fmt: None,
                    color_space: None,
                    color_transfer: None,
                    color_primaries: None,
                    color_range: None,
                }),
                audio: None,
                audio_streams: 0,
            },
        }
    }

    #[test]
    fn layout_quantizes_to_frames_and_maps_back() {
        let mut p = Project::new("t");
        p.assets.insert("a".into(), asset("a", 60));
        // 1.01 s at 30 fps = 30.3 frames -> 30 frames.
        p.clips.insert(
            "c1".into(),
            Clip::new(
                "c1",
                "a",
                Time::from_secs(2),
                Time::parse_secs("3.01").unwrap(),
            ),
        );
        p.clips.insert(
            "c2".into(),
            Clip::new("c2", "a", Time::from_secs(10), Time::from_secs(12)),
        );
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip { clip: "c2".into() },
        ];
        let l = p.layout();
        assert_eq!(
            l.iter().map(|x| (x.start, x.frames)).collect::<Vec<_>>(),
            vec![(0, 30), (30, 30), (60, 60)]
        );
        assert_eq!(p.total_frames(), 120);
        assert_eq!(p.duration(), Time::from_secs(4));
        let (placed, src) = p.locate(75).unwrap();
        assert_eq!(placed.label(), "c2");
        assert_eq!(src, Some(Time::parse_secs("10.5").unwrap()));
        let (gap, src) = p.locate(45).unwrap();
        assert_eq!(gap.kind, PlacedKind::Gap);
        assert_eq!(src, None);
        assert!(p.locate(120).is_none());
    }

    #[test]
    fn json_round_trip_and_version_guard() {
        let mut p = Project::new("round");
        p.assets.insert("a".into(), asset("a", 5));
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::ZERO, Time::from_secs(1)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        p.values
            .insert("t0".into(), Scalar::Time(Time::from_millis(1500)));
        let text = p.to_json();
        let back = Project::from_json(&text).unwrap();
        assert_eq!(back, p);
        assert_eq!(back.content_id(), p.content_id());
        let newer = text.replace("\"version\": 1", "\"version\": 99");
        assert!(Project::from_json(&newer).unwrap_err().contains("newer"));
        assert!(Project::from_json("{}").is_err());
    }

    #[test]
    fn audio_track_layout_round_trip_and_pruning() {
        let mut p = Project::new("a2");
        p.assets.insert("a".into(), asset("a", 60));
        p.clips.insert(
            "bed".into(),
            Clip::new(
                "bed",
                "a",
                Time::from_secs(10),
                Time::parse_secs("12.5").unwrap(),
            ),
        );
        let empty = p.clone();
        assert!(p.audio_track().is_none());
        p.audio_track_mut().items.push(Item::Placed {
            clip: "bed".into(),
            at: Time::from_secs(3),
        });
        assert_eq!(p.timeline.tracks.len(), 2);
        assert_eq!(p.audio_track().unwrap().kind, TrackKind::Audio);
        let l = p.audio_layout();
        assert_eq!(l.len(), 1);
        assert_eq!(
            (l[0].start, l[0].end, l[0].src_in),
            (
                Time::from_secs(3),
                Time::parse_secs("5.5").unwrap(),
                Time::from_secs(10)
            ),
            "exact source length, not frame-quantized"
        );
        assert!(p.layout().is_empty(), "A2 does not affect V1");
        let text = p.to_json();
        assert!(text.contains("\"type\": \"placed\"") && text.contains("\"kind\": \"audio\""));
        assert_eq!(Project::from_json(&text).unwrap(), p);
        p.audio_track_mut().items.clear();
        p.prune_empty_tracks();
        assert_eq!(p, empty);
        assert_eq!(p.content_id(), empty.content_id());
        // The first track must be V1.
        let swapped = text.replacen("\"kind\": \"video\"", "\"kind\": \"audio\"", 1);
        assert!(Project::from_json(&swapped).unwrap_err().contains("V1"));
    }

    #[test]
    fn dissolves_overlap_their_neighbours() {
        let mut p = Project::new("x");
        p.assets.insert("a".into(), asset("a", 60));
        for (id, from) in [("c1", 0), ("c2", 10), ("c3", 20)] {
            p.clips.insert(
                id.into(),
                Clip::new(id, "a", Time::from_secs(from), Time::from_secs(from + 2)),
            );
        }
        let dissolve = |ms| Item::Transition {
            kind: TransitionKind::Dissolve,
            duration: Time::from_millis(ms),
        };
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            dissolve(500),
            Item::Clip { clip: "c2".into() },
            Item::Clip { clip: "c3".into() },
        ];
        let l = p.layout();
        assert_eq!(
            l.iter().map(|x| (x.start, x.frames)).collect::<Vec<_>>(),
            vec![(0, 60), (45, 15), (45, 60), (105, 60)]
        );
        assert_eq!(
            l[1].kind,
            PlacedKind::Transition {
                kind: TransitionKind::Dissolve,
                from: "c1".into(),
                to: "c2".into()
            }
        );
        assert_eq!(l[1].label(), "dissolve");
        assert_eq!(p.total_frames(), 165, "180 minus the 15-frame overlap");
        // Frames in the overlap map to the dissolve; others to their clip.
        assert_eq!(p.locate(50).unwrap().0.label(), "dissolve");
        assert_eq!(p.locate(44).unwrap().0.label(), "c1");
        let (c2, src) = p.locate(60).unwrap();
        assert_eq!(
            (c2.label(), src),
            ("c2", Some(Time::parse_secs("10.5").unwrap()))
        );
        let text = p.to_json();
        assert!(
            text.contains("\"type\": \"transition\"") && text.contains("\"kind\": \"dissolve\"")
        );
        assert_eq!(Project::from_json(&text).unwrap(), p);

        // A dissolve that does not sit between two clips is ignored by the layout.
        p.main_track_mut().items.insert(0, dissolve(500));
        assert_eq!(p.total_frames(), 165);

        // Removing a clip takes the dissolves touching it along.
        let mut q = p.clone();
        assert_eq!(q.remove_clip_uses("c2"), 1);
        assert_eq!(
            q.main_track().items,
            vec![
                dissolve(500),
                Item::Clip { clip: "c1".into() },
                Item::Clip { clip: "c3".into() }
            ]
        );
        assert_eq!(
            p.remove_v1_items(&[1]),
            2,
            "c1 and the dissolves on both sides"
        );
        assert_eq!(
            p.main_track().items,
            vec![
                Item::Clip { clip: "c2".into() },
                Item::Clip { clip: "c3".into() }
            ]
        );
    }

    #[test]
    fn overlay_tracks_layout_in_drawing_order() {
        let mut p = Project::new("ov");
        p.assets.insert("a".into(), asset("a", 60));
        p.clips.insert(
            "base".into(),
            Clip::new("base", "a", Time::ZERO, Time::from_secs(10)),
        );
        p.main_track_mut().items.push(Item::Clip {
            clip: "base".into(),
        });
        let empty = p.clone();
        let mut pip = Clip::new(
            "pip",
            "a",
            Time::from_secs(5),
            Time::parse_secs("6.01").unwrap(),
        );
        pip.transform = Some(Transform {
            scale: 0.4,
            x: 0.75,
            y: 0.25,
            ..Transform::default()
        });
        p.clips.insert("pip".into(), pip);
        p.clips.insert(
            "logo".into(),
            Clip::new("logo", "a", Time::ZERO, Time::from_secs(2)),
        );
        // V3 created first; V2 is inserted before it so tracks stay in drawing order.
        p.overlay_track_mut("V3").items.push(Item::Placed {
            clip: "logo".into(),
            at: Time::ZERO,
        });
        p.audio_track_mut();
        p.overlay_track_mut("V2").items.push(Item::Placed {
            clip: "pip".into(),
            // 1.01 s at 30 fps = frame 30.3 -> 30.
            at: Time::parse_secs("1.01").unwrap(),
        });
        let ids: Vec<&str> = p.timeline.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["V1", "V2", "V3", "A2"]);
        let l = p.overlay_layout();
        assert_eq!(
            l.iter()
                .map(|x| (x.track.as_str(), x.clip.as_str(), x.start, x.frames))
                .collect::<Vec<_>>(),
            vec![("V2", "pip", 30, 30), ("V3", "logo", 0, 60)],
            "frame-quantized like V1; V2 draws below V3"
        );
        assert_eq!(l[0].src_in, Time::from_secs(5));
        assert_eq!(
            p.total_frames(),
            300,
            "overlays do not change the timeline length"
        );
        let text = p.to_json();
        assert!(text.contains("\"transform\"") && text.contains("\"V3\""));
        assert_eq!(Project::from_json(&text).unwrap(), p);
        // Removing every use drops the empty tracks again.
        p.remove_clip_uses("pip");
        p.remove_clip_uses("logo");
        p.clips.remove("pip");
        p.clips.remove("logo");
        assert_eq!(p, empty);
        assert_eq!(overlay_track_number("V9"), Some(9));
        assert_eq!(overlay_track_number("V1"), None);
        assert_eq!(overlay_track_number("V10"), None);
    }

    #[test]
    fn transform_geometry_is_even_and_frame_relative() {
        let t = Transform {
            scale: 0.4,
            x: 0.75,
            y: 0.25,
            ..Transform::default()
        };
        // 16:9 source in a 16:9 frame: 40% of the frame, centred at (75%, 25%).
        let r = t.rect((1920, 1080), (1920, 1080)).unwrap();
        assert_eq!((r.w, r.h, r.x, r.y), (768, 432, 1056, 54));
        assert_eq!(r.crop, (0, 0, 1920, 1080));
        assert!(r.inside((1920, 1080)) && r.visible_in((1920, 1080)));
        // The same composition at preview size.
        let r = t.rect((1920, 1080), (640, 360)).unwrap();
        assert_eq!((r.w, r.h, r.x, r.y), (256, 144, 352, 18));
        // A 4:3 source is fitted by height; the default transform covers the frame height.
        let full = Transform::default().rect((640, 480), (1280, 720)).unwrap();
        assert_eq!((full.w, full.h, full.x, full.y), (960, 720, 160, 0));
        // Crop the left and right quarters: the remaining 320x480 is fitted by height.
        let c = Transform {
            crop: [0.25, 0.0, 0.25, 0.0],
            ..Transform::default()
        };
        let r = c.rect((640, 480), (1280, 720)).unwrap();
        assert_eq!(r.crop, (160, 0, 320, 480));
        assert_eq!((r.w, r.h, r.x, r.y), (480, 720, 400, 0));
        // Odd results round to even numbers.
        let odd = Transform {
            scale: 0.5,
            ..Transform::default()
        };
        let r = odd.rect((320, 180), (320, 180)).unwrap();
        assert_eq!((r.w, r.h, r.x, r.y), (160, 90, 80, 46));
        // Partly and wholly outside.
        let off = Transform { x: 1.0, ..odd };
        let r = off.rect((320, 180), (320, 180)).unwrap();
        assert!(!r.inside((320, 180)) && r.visible_in((320, 180)));
        let gone = Transform { x: 2.0, ..odd };
        assert!(
            !gone
                .rect((320, 180), (320, 180))
                .unwrap()
                .visible_in((320, 180))
        );
        assert!(odd.rect((0, 0), (320, 180)).is_none());
    }

    #[test]
    fn speed_scales_clip_length_and_source_mapping() {
        let mut p = Project::new("sp");
        p.assets.insert("a".into(), asset("a", 60));
        let mut fast = Clip::new("fast", "a", Time::from_secs(1), Time::from_secs(3));
        fast.speed = Speed::new(2, 1).unwrap();
        let mut slow = Clip::new(
            "slow",
            "a",
            Time::from_secs(10),
            Time::parse_secs("10.5").unwrap(),
        );
        slow.speed = Speed::new(1, 2).unwrap();
        // 1.01 s at 1/3 speed = 3.03 s = 90.9 frames -> 91.
        let mut third = Clip::new("third", "a", Time::ZERO, Time::parse_secs("1.01").unwrap());
        third.speed = Speed::new(1, 3).unwrap();
        let fps = p.settings.fps;
        assert_eq!(
            (fast.frames(fps), slow.frames(fps), third.frames(fps)),
            (30, 30, 91)
        );
        for c in [fast, slow, third] {
            p.clips.insert(c.id.clone(), c);
        }
        p.main_track_mut().items = ["fast", "slow", "third"]
            .iter()
            .map(|c| Item::Clip {
                clip: c.to_string(),
            })
            .collect();
        let l = p.layout();
        let PlacedKind::Clip { src_out, speed, .. } = &l[1].kind else {
            panic!("clip")
        };
        assert_eq!(
            (*src_out, *speed),
            (Time::parse_secs("10.5").unwrap(), Speed::new(1, 2).unwrap())
        );
        // Timeline frame 10 of the 2x clip shows source 1 s + 20 frames; frame 45 of the
        // timeline (15 into the 0.5x clip) shows source 10.25 s.
        assert_eq!(
            p.locate(10).unwrap().1,
            Some(
                Time::parse_secs("1")
                    .unwrap()
                    .saturating_add(fps.frames_to_time(20))
            )
        );
        assert_eq!(
            p.locate(45).unwrap().1,
            Some(Time::parse_secs("10.25").unwrap())
        );
        // Audio items last exactly src_len / speed; the JSON carries the ratio only when set.
        let mut bed = Clip::new("bed", "a", Time::ZERO, Time::from_secs(3));
        bed.speed = Speed::new(3, 2).unwrap();
        p.clips.insert("bed".into(), bed);
        p.audio_track_mut().items.push(Item::Placed {
            clip: "bed".into(),
            at: Time::ZERO,
        });
        assert_eq!(p.audio_layout()[0].end, Time::from_secs(2));
        let text = p.to_json();
        assert!(text.contains("\"speed\": {") && text.contains("\"num\": 3"));
        assert_eq!(Project::from_json(&text).unwrap(), p);
        assert!(!Project::new("x").to_json().contains("speed"));
    }

    #[test]
    fn keyframes_interpolate_linearly_and_hold_outside() {
        let pts = [
            (Time::ZERO, -20.0),
            (Time::from_secs(2), 0.0),
            (Time::from_secs(3), -6.0),
        ];
        assert_eq!(interpolate(&pts, Time(-5)), Some(-20.0));
        assert_eq!(interpolate(&pts, Time::from_millis(500)), Some(-15.0));
        assert_eq!(interpolate(&pts, Time::from_secs(2)), Some(0.0));
        assert_eq!(
            interpolate(&pts, Time::parse_secs("2.5").unwrap()),
            Some(-3.0)
        );
        assert_eq!(interpolate(&pts, Time::from_secs(9)), Some(-6.0));
        assert_eq!(interpolate(&[], Time::ZERO), None);
        let mut c = Clip::new("pip", "a", Time::ZERO, Time::from_secs(2));
        assert_eq!(c.transform_at(Time::ZERO), None);
        c.keys.scale = vec![Key::new(Time::ZERO, 0.2), Key::new(Time::from_secs(1), 0.6)];
        c.keys.pos = vec![
            PosKey {
                at: Time::ZERO,
                x: 0.25,
                y: 0.5,
                curve: Default::default(),
            },
            PosKey {
                at: Time::from_secs(1),
                x: 0.75,
                y: 0.5,
                curve: Default::default(),
            },
        ];
        let mid = c.transform_at(Time::from_millis(500)).unwrap();
        assert!((mid.scale - 0.4).abs() < 1e-12 && (mid.x - 0.5).abs() < 1e-12);
        assert_eq!(
            (mid.opacity, mid.y),
            (1.0, 0.5),
            "unkeyed values keep the transform's"
        );
        assert_eq!(c.keys.picture_times(), vec![Time::ZERO, Time::from_secs(1)]);
        assert!(c.keys.animates_picture() && !c.keys.is_empty());
        let text = serde_json::to_string(&c).unwrap();
        assert!(
            text.contains("\"keys\":{\"scale\":[{\"at\":0,\"v\":0.2}"),
            "{text}"
        );
        assert!(
            !text.contains("volume") && !text.contains("opacity"),
            "{text}"
        );
        assert_eq!(serde_json::from_str::<Clip>(&text).unwrap(), c);
    }

    #[test]
    fn split_keeps_the_source_fades_speed_and_curves() {
        let fps = Rate::fps(30);
        let mut c = Clip::new("c", "a", Time::from_secs(1), Time::from_secs(5));
        c.speed = Speed::new(2, 1).unwrap();
        c.fade_in = Time::from_millis(300);
        c.fade_out = Time::from_millis(200);
        c.gain_db = -3.0;
        c.keys.volume = vec![
            Key::new(Time::ZERO, -20.0),
            Key::new(Time::from_secs(2), 0.0),
        ];
        // 4 s at 2x = 60 frames; cut after 15 frames (0.5 s of timeline = 1 s of source).
        let (a, b) = c.split(15, fps, ("c_a", "c_b")).unwrap();
        assert_eq!((a.id.as_str(), b.id.as_str()), ("c_a", "c_b"));
        assert_eq!(
            (a.src_in, a.src_out, b.src_in, b.src_out),
            (
                Time::from_secs(1),
                Time::from_secs(2),
                Time::from_secs(2),
                Time::from_secs(5)
            )
        );
        assert_eq!((a.frames(fps), b.frames(fps)), (15, 45));
        assert_eq!(
            (a.fade_in, a.fade_out, b.fade_in, b.fade_out),
            (
                Time::from_millis(300),
                Time::ZERO,
                Time::ZERO,
                Time::from_millis(200)
            )
        );
        assert_eq!((a.speed, b.gain_db), (c.speed, -3.0));
        // The ramp continues: a ends at -15 dB at 0.5 s, b starts there.
        let kv = |k: &Keys| k.volume.iter().map(|k| (k.at, k.v)).collect::<Vec<_>>();
        assert_eq!(
            kv(&a.keys),
            vec![(Time::ZERO, -20.0), (Time::from_millis(500), -15.0)]
        );
        assert_eq!(
            kv(&b.keys),
            vec![(Time::ZERO, -15.0), (Time::parse_secs("1.5").unwrap(), 0.0)]
        );
        // Keys entirely before the cut stay as they are; b holds the last value.
        let mut d = Clip::new("d", "a", Time::ZERO, Time::from_secs(4));
        d.keys.pos = vec![
            PosKey {
                at: Time::ZERO,
                x: 0.2,
                y: 0.4,
                curve: Default::default(),
            },
            PosKey {
                at: Time::from_secs(1),
                x: 0.8,
                y: 0.6,
                curve: Default::default(),
            },
        ];
        let (a, b) = d.split(60, fps, ("d_a", "d_b")).unwrap();
        assert_eq!(a.keys.pos, d.keys.pos);
        assert_eq!(
            b.keys.pos,
            vec![PosKey {
                at: Time::ZERO,
                x: 0.8,
                y: 0.6,
                curve: Default::default()
            }]
        );
        assert!(d.split(0, fps, ("x", "y")).is_none() && d.split(120, fps, ("x", "y")).is_none());
    }

    #[test]
    fn head_trims_keep_keys_on_the_material() {
        let k = Keys {
            volume: vec![
                Key::new(Time::ZERO, -20.0),
                Key::new(Time::from_secs(2), 0.0),
            ],
            ..Keys::default()
        };
        let later = k.shifted(Time::from_secs(1));
        assert_eq!(
            later.volume.iter().map(|k| (k.at, k.v)).collect::<Vec<_>>(),
            vec![(Time::ZERO, -10.0), (Time::from_secs(1), 0.0)]
        );
        let earlier = k.shifted(Time::from_millis(-500));
        assert_eq!(earlier.volume[0].at, Time::from_millis(500));
        assert!(Keys::default().shifted(Time::from_secs(1)).is_empty());
    }

    #[test]
    fn content_id_changes_with_content() {
        let mut p = Project::new("x");
        let a = p.content_id();
        p.saved_rev = 7;
        assert_eq!(a, p.content_id(), "the saved revision is not content");
        p.settings.fps = Rate::fps(25);
        assert_ne!(a, p.content_id());
    }

    #[test]
    fn ids_skip_existing() {
        let mut p = Project::new("x");
        p.clips.insert(
            "clip_1".into(),
            Clip::new("clip_1", "a", Time::ZERO, Time::from_secs(1)),
        );
        assert_eq!(p.next_clip_id(), "clip_2");
        assert_eq!(p.next_asset_id(), "a1");
        assert_eq!(p.next_annotation_id(), "n1");
    }

    #[test]
    fn eased_keys_follow_their_curves_and_split_exactly() {
        let ms = Time::from_millis;
        let k = |at, v, e| Key {
            at: ms(at),
            v,
            curve: Curve::of(e),
        };
        let keys = vec![
            k(0, -40.0, Ease::Ease),
            k(2000, 0.0, Ease::Hold),
            k(3000, -10.0, Ease::EaseIn),
            k(5000, 10.0, Ease::EaseOut),
            k(7000, 0.0, Ease::Linear),
        ];
        let at = |t| key_value(&keys, ms(t)).unwrap();
        assert!(
            (at(500) - (-40.0 + 40.0 * 0.15625)).abs() < 1e-9,
            "smoothstep at 1/4"
        );
        assert!((at(1000) - -20.0).abs() < 1e-9);
        assert_eq!(at(2999), 0.0, "hold until the next key");
        assert_eq!(at(3000), -10.0);
        assert!(
            (at(3500) - (-10.0 + 20.0 * 0.0625)).abs() < 1e-9,
            "ease_in at 1/4"
        );
        assert!(
            (at(5500) - (10.0 - 10.0 * 0.4375)).abs() < 1e-9,
            "ease_out at 1/4"
        );
        // Splitting anywhere keeps both halves on the original curve.
        for cut in [700, 2000, 2500, 3300, 4100, 6000] {
            let clip = Keys {
                volume: keys.clone(),
                ..Keys::default()
            };
            let (a, b) = clip.split(ms(cut));
            for t in (0..7500).step_by(37) {
                let (part, local) = if t < cut {
                    (&a.volume, ms(t))
                } else {
                    (&b.volume, ms(t - cut))
                };
                let got = key_value(part, local).unwrap();
                assert!(
                    (got - at(t)).abs() < 1e-6,
                    "cut {cut}, t {t}: {got} vs {}",
                    at(t)
                );
            }
        }
        // Linear keys serialize as before; eased ones name their ease (and a split part its span).
        let json = serde_json::to_string(&Key::new(ms(0), 1.0)).unwrap();
        assert!(!json.contains("ease"), "{json}");
        let (a, _) = Keys {
            volume: keys.clone(),
            ..Keys::default()
        }
        .split(ms(1000));
        let json = serde_json::to_string(&a.volume[0]).unwrap();
        assert!(
            json.contains("\"ease\":\"ease\"") && json.contains("\"span\":[0.0,0.5]"),
            "{json}"
        );
        let back: Key = serde_json::from_str(&json).unwrap();
        assert_eq!(back, a.volume[0]);
    }
}

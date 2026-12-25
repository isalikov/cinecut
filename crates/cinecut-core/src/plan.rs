//! Backend-independent render planning.
//!
//! A `RenderPlan` is a validated, fully resolved description of what to render: an ordered
//! list of segments with exact frame and sample counts. Sample counts are derived from
//! cumulative frame positions so audio and video stay in sync to within one sample. Backends
//! (FFmpeg today) compile a plan; they never interpret the project directly.
//!
//! Positioned audio items (the `A2` music track) become `AudioLayer`s mixed over the V1
//! audio. Their offsets and lengths are exact sample counts relative to the plan start.
//!
//! Overlay video items (`V2`..`V9`) become `PlannedOverlay`s drawn over the joined picture in
//! track order, with their source sound (unless muted) as extra `AudioLayer`s whose sample
//! positions follow the same cumulative frame positions as V1.
//!
//! A range that starts inside a clip seeks into it only when that is frame-exact (normal
//! speed, source at the timeline rate); otherwise the clip is decoded from its start through
//! the same graph as a full render and `skip` frames are dropped after resampling, so a range
//! shows exactly the frames of the full render.
//!
//! A dissolve makes a segment overlap the previous one (`dissolve_in`). A range render never
//! cuts a dissolve: when the range starts or ends inside one, the segments cover the whole
//! dissolve (`pre_roll`/`post_roll` extra frames) and the backend trims the joined result, so
//! the blend keeps its exact progress.
//!
//! A clip whose source is drawn or that has effects gets a `Paint`: a picture Cinecut computes
//! before the render and the renderer reads instead of the source. Every segment says which clip
//! frame it starts at (`clip_frame`; overlays: `head`), so the painted frames of a range or part
//! are the frames of the whole. Plans of projects without drawings and effects have no paint.

use crate::effect::{self, Drawing, EffectDef, EffectUse};
use crate::fx::{FxValue, ImageFile, LutFile};
use crate::look::Look;
use crate::project::{
    Clip, Item, Key, Keys, OverlayRect, PlacedKind, Project, TitlePos, Transform, TransitionKind,
    fnv1a64,
};
use crate::text::FontFile;
use crate::time::{Rate, Speed, Time};
use crate::validate::{self, Diagnostic};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct RenderPlan {
    pub width: u32,
    pub height: u32,
    pub fps: Rate,
    pub sample_rate: u32,
    /// Timeline frame where this plan starts (non-zero for range renders).
    pub start_frame: i64,
    /// Output frames and samples.
    pub total_frames: i64,
    pub total_samples: i64,
    /// Frames rendered before `start_frame` / after the output end and trimmed away (a range
    /// boundary inside a dissolve). Segments cover
    /// `[start_frame - pre_roll, start_frame + total_frames + post_roll)`.
    pub pre_roll: i64,
    pub post_roll: i64,
    /// Samples of the pre-roll (relative to the first segment).
    pub pre_roll_samples: i64,
    pub segments: Vec<Segment>,
    /// Audio mixed over the segments' audio: A2 items, then the sound of overlay items.
    pub audio_layers: Vec<AudioLayer>,
    /// Overlay pictures drawn over the joined segments (before titles), in drawing order.
    pub overlays: Vec<PlannedOverlay>,
    /// Titles drawn over the picture after the segments are joined, in drawing order.
    pub titles: Vec<PlannedTitle>,
    /// Gain and peak limit applied to the final mix. `plan()` leaves it unset; the engine sets
    /// it from a measurement of the mix when the project has a loudness target.
    pub master: Option<Master>,
    /// Grade and LUT of the whole frame, after overlays and before titles.
    pub look: Option<crate::look::Look>,
    /// Content id of the project state this plan was built from.
    pub content_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    /// Timeline frame of the first frame of this segment (absolute).
    pub timeline_start: i64,
    pub frames: i64,
    pub samples: i64,
    pub source: SegmentSource,
    /// Clip id, when the segment comes from a clip.
    pub clip: Option<String>,
    pub fade_in_frames: i64,
    pub fade_out_frames: i64,
    pub gain_db: f64,
    pub mute: bool,
    /// Frames and samples this segment overlaps the previous one with a dissolve (0 = cut).
    pub dissolve_in: i64,
    pub dissolve_in_samples: i64,
    /// How the picture passes over that overlap.
    pub transition: TransitionKind,
    /// Playback speed of the source (picture resampled, sound time-stretched).
    pub speed: Speed,
    /// Frames and samples decoded from `src_in` and dropped before the segment starts (a
    /// range starting inside a sped or rate-converted clip).
    pub skip: i64,
    pub skip_samples: i64,
    /// Volume keyframes (clip-local times; they replace `gain_db`) and the clip-local time of
    /// the segment's first frame.
    pub volume_keys: Vec<Key>,
    pub key_offset: Time,
    /// The clip's grade and LUT (`None` when it has effects: then it comes before them, see
    /// `Paint::look`).
    pub look: Option<crate::look::Look>,
    /// The clip frame (from its first frame on V1, gaps likewise) of the segment's first frame.
    pub clip_frame: i64,
    /// The picture to show instead of the source's (a drawing or effects); the sound still
    /// comes from `source`.
    pub paint: Option<Box<Paint>>,
}

/// A picture Cinecut computes before the render: a drawn source, effects on a clip, or both. The
/// renderer reads the result instead of the source; the sound still comes from the source.
///
/// The painted picture has one frame per clip frame, at the timeline rate and the frame's size
/// (previews draw the same composition smaller), transparent where nothing is drawn, BT.709
/// limited range, with speed and conversions applied (and look and crop, when there are effects).
/// A segment shows its frames `clip_frame..clip_frame + frames`, an overlay `head..head + frames`.
/// The fields of a segment or overlay that describe the source (`src_in`, `speed`, `skip`,
/// `seekable`, `picture`) keep describing it, for the sound; the painted picture needs none of
/// them. An overlay's transform applies to the painted frame (`src_size` is its size).
///
/// With effects, the clip's look and crop come before the first effect, so an effect that changes
/// nothing leaves the picture as it was, in colour and in place. `Paint` carries both in every
/// case (`look`, `crop`, part of `key()`), but who applies them depends on the source: for
/// footage, media does, while decoding it for the painter, with the filters it uses without
/// effects (so such a clip stays bit-exact); for a drawn source, the painter does, on the drawing
/// that is the first effect's `picture`. The segment or overlay then has neither. Without effects
/// both stay on the segment or overlay, as for any clip.
#[derive(Debug, Clone, PartialEq)]
pub struct Paint {
    pub clip: String,
    pub fps: Rate,
    /// The project's frame: the units of drawings and the `w`, `h` of effects (a preview draws
    /// the same composition smaller).
    pub frame: (u32, u32),
    /// What a drawn source shows. Its clock at clip frame k is `src_in + speed · k / fps`,
    /// exact (nothing is sampled), on a source of length `src_len` (its `dur`).
    pub drawing: Option<Drawing>,
    /// Effects in the order applied, and the definitions they name.
    pub fx: Vec<EffectUse>,
    pub effects: BTreeMap<String, EffectDef>,
    pub src_in: Time,
    pub speed: Speed,
    pub src_len: Time,
    /// Clip length in frames: `dur` of effects without a `part`, whose `t` is k / fps.
    pub clip_frames: i64,
    /// The clip's own picture for its effects: its footage; empty for a drawn source, whose
    /// picture is `drawing`. A list, so that clips can become parameters later.
    pub inputs: Vec<PaintInput>,
    /// With effects, the clip's grade and LUT, before the first effect: applied by media while
    /// decoding footage, by the painter for a drawn source (the segment or overlay then has
    /// none). Without effects it is `None` and the look stays on the segment or overlay.
    pub look: Option<Look>,
    /// With effects, the crop of the overlay's transform: fractions of the clip's own picture cut
    /// from its left, top, right and bottom before the first effect, applied like `look` (by
    /// media for footage, by the painter for a drawing; the overlay's transform then has none).
    /// Zeros without effects (the crop stays in the transform) and on V1.
    pub crop: [f64; 4],
}

/// Footage an effect reads as `picture`: decoded from `src_in` at `speed`, resampled to the
/// timeline rate, converted to BT.709 limited range (`picture`), graded (`Paint::look`) and
/// fitted into the frame: like a V1 clip on V1, cropped and placed as `Paint::picture_rect` says
/// on an overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct PaintInput {
    pub asset: String,
    pub path: String,
    pub fingerprint: String,
    pub src_in: Time,
    pub speed: Speed,
    /// Display size of the source.
    pub size: (u32, u32),
    pub picture: SourcePicture,
    /// Seeking to a clip frame is frame-exact (normal speed, source at the timeline rate);
    /// otherwise frames are decoded from `src_in` and the first ones dropped.
    pub seekable: bool,
}

impl Paint {
    /// Where the clip's own picture lands on a canvas of `canvas` pixels, before the effects:
    /// cropped (`crop`, in pixels of the source) and fitted, all even, exactly as an overlay
    /// without effects is placed in a frame of that size (`Transform::rect`). A drawing is drawn
    /// at the canvas size. A V1 clip (no crop) may be fitted as the V1 graph fits footage instead.
    pub fn picture_rect(&self, canvas: (u32, u32)) -> Option<OverlayRect> {
        let source = self.inputs.first().map_or(canvas, |i| i.size);
        Transform {
            crop: self.crop,
            ..Transform::default()
        }
        .rect(source, canvas)
    }

    /// The files drawing it reads: the pictures and fonts of its drawing (template and
    /// arguments), of its definitions and of the arguments of its effects, the LUTs of its
    /// definitions, and the LUT of a drawn source's look (footage gets its look from the
    /// decoder). Each once, as the project recorded them.
    pub fn files(&self) -> PaintFiles {
        let mut out = PaintFiles::default();
        if let Some(d) = &self.drawing {
            if let effect::DrawingSource::Svg { images, fonts, .. } = &d.source {
                images.values().for_each(|f| out.image(f));
                fonts.values().for_each(|f| out.font(f));
            }
            d.args.values().for_each(|v| out.value(v));
            if let Some(l) = self.look.as_ref().and_then(|l| l.lut.as_ref()) {
                out.lut(&LutFile {
                    path: l.path.clone(),
                    fingerprint: l.fingerprint.clone(),
                });
            }
        }
        for u in &self.fx {
            u.args.values().for_each(|v| out.value(v));
        }
        for def in self.effects.values() {
            def.images.values().for_each(|f| out.image(f));
            def.fonts.values().for_each(|f| out.font(f));
            def.luts.values().for_each(|f| out.lut(f));
        }
        out
    }

    /// A stable key of everything that decides the painted pixels apart from the output size and
    /// the painter's version, which a cache adds: equal keys give equal pictures at every clip
    /// frame. The frame size is in it: it is the unit of drawings and effects (`frame`). Positions on the timeline, fades and transforms do not count, nor where files are
    /// (their fingerprints do).
    pub fn key(&self) -> String {
        let mut v = json!({ "paint": 1, "fps": self.fps, "frame": self.frame });
        if let Some(d) = &self.drawing {
            v["drawing"] = json!(d);
            v["clock"] = json!([self.src_in, self.speed, self.src_len]);
        }
        if !self.fx.is_empty() {
            v["fx"] = json!(self.fx);
            v["look"] = json!(self.look);
            v["crop"] = json!(self.crop);
            v["inputs"] = self
                .inputs
                .iter()
                .map(|i| json!([i.fingerprint, i.src_in, i.speed, i.size, i.picture]))
                .collect();
            if self.fx.iter().any(|u| u.part.is_none()) {
                v["frames"] = json!(self.clip_frames);
            }
        }
        if !self.effects.is_empty() {
            v["effects"] = json!(self.effects);
        }
        unplaced(&mut v);
        format!(
            "{:016x}",
            fnv1a64(&serde_json::to_vec(&v).unwrap_or_default())
        )
    }
}

/// The files a [`Paint`] reads, each once.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaintFiles {
    pub images: Vec<ImageFile>,
    pub fonts: Vec<FontFile>,
    pub luts: Vec<LutFile>,
}

impl PaintFiles {
    fn image(&mut self, f: &ImageFile) {
        if !self.images.contains(f) {
            self.images.push(f.clone());
        }
    }

    fn font(&mut self, f: &FontFile) {
        if !self.fonts.contains(f) {
            self.fonts.push(f.clone());
        }
    }

    fn lut(&mut self, f: &LutFile) {
        if !self.luts.contains(f) {
            self.luts.push(f.clone());
        }
    }

    fn value(&mut self, v: &FxValue) {
        match v {
            FxValue::Image(f) => self.image(f),
            FxValue::Font(f) => self.font(f),
            FxValue::List(items) => items.iter().for_each(|v| self.value(v)),
            _ => {}
        }
    }
}

/// Drop what names a place rather than content: the path of every file that has a fingerprint,
/// and the file an SVG template was read from.
fn unplaced(v: &mut Value) {
    match v {
        Value::Object(m) => {
            if m.contains_key("fingerprint") {
                m.remove("path");
            }
            if m.get("type").and_then(Value::as_str) == Some("svg") {
                m.remove("file");
            }
            m.values_mut().for_each(unplaced);
        }
        Value::Array(a) => a.iter_mut().for_each(unplaced),
        _ => {}
    }
}

/// The paint of a clip, when its source is drawn or it has effects: what renders draw for it,
/// and what `watch` draws directly for a drawn clip (a clip over the whole asset for an asset).
pub fn paint_of(project: &Project, c: &Clip) -> Option<Box<Paint>> {
    let a = project.assets.get(&c.asset)?;
    if !project.is_painted(c) {
        return None;
    }
    let fps = project.settings.fps;
    let drawing = a.drawing.as_deref().cloned();
    let names = c.fx.iter().map(|u| u.effect.as_str());
    let effects = effect::needed(
        &project.effects,
        names.chain(drawing.as_ref().and_then(Drawing::effect)),
    );
    let inputs = match (&drawing, a.media.video.as_ref()) {
        (None, Some(v)) => vec![PaintInput {
            asset: a.id.clone(),
            path: a.path.clone(),
            fingerprint: a.fingerprint.clone(),
            src_in: c.src_in,
            speed: c.speed,
            size: (v.display_width, v.display_height),
            picture: source_picture(a),
            seekable: seekable(project, &a.id, c.speed),
        }],
        _ => Vec::new(),
    };
    Some(Box::new(Paint {
        clip: c.id.clone(),
        fps,
        frame: (project.settings.width, project.settings.height),
        drawing,
        fx: c.fx.clone(),
        effects,
        src_in: c.src_in,
        speed: c.speed,
        src_len: a.media.duration,
        clip_frames: c.frames(fps).max(0),
        inputs,
        look: (!c.fx.is_empty())
            .then(|| c.look.as_deref().cloned())
            .flatten(),
        crop: (c.transform.as_ref())
            .filter(|_| !c.fx.is_empty())
            .map_or([0.0; 4], |t| t.crop),
    }))
}

/// The paint of definition `name` alone, with its defaults, over `frames` frames from its start:
/// what `watch target="effect:name"` shows. `picture` says that the definition treats a picture
/// (the caller compiled it); a neutral input of the frame's size stands for it, whose frames the
/// caller supplies. Otherwise the definition is drawn as a clip of its own.
pub fn effect_paint(
    project: &Project,
    name: &str,
    frames: i64,
    picture: bool,
) -> Option<Box<Paint>> {
    if !project.effects.contains_key(name) {
        return None;
    }
    let fps = project.settings.fps;
    let frame = (project.settings.width, project.settings.height);
    let (drawing, fx, inputs) = if picture {
        let neutral = PaintInput {
            asset: String::new(),
            path: String::new(),
            fingerprint: "neutral".into(),
            src_in: Time::ZERO,
            speed: Speed::ONE,
            size: frame,
            picture: SourcePicture::default(),
            seekable: true,
        };
        let used = EffectUse::new(name, BTreeMap::new());
        (None, vec![used], vec![neutral])
    } else {
        let drawn = Drawing {
            source: effect::DrawingSource::Effect { name: name.into() },
            args: BTreeMap::new(),
        };
        (Some(drawn), Vec::new(), Vec::new())
    };
    Some(Box::new(Paint {
        clip: format!("effect:{name}"),
        fps,
        frame,
        drawing,
        fx,
        effects: effect::needed(&project.effects, std::iter::once(name)),
        src_in: Time::ZERO,
        speed: Speed::ONE,
        src_len: fps.frames_to_time(frames),
        clip_frames: frames.max(1),
        inputs,
        look: None,
        crop: [0.0; 4],
    }))
}

/// A plan of clip `id` by itself, for its frames `range`: on V1, or (`overlay`) on V2 over a
/// gap, without the timeline's position, scale, opacity, fades and keys (its crop kept: with
/// effects it comes before them) and without the rest of the project. Its painted picture is
/// decoded as in any render of the clip: what `watch` shows a clip with effects from.
pub fn clip_alone(
    project: &Project,
    id: &str,
    overlay: bool,
    range: (i64, i64),
) -> Result<RenderPlan, Vec<Diagnostic>> {
    let mut p = project.clone();
    let fps = p.settings.fps;
    let Some(c) = p.clips.get_mut(id) else {
        return Err(vec![Diagnostic::new(
            validate::Severity::Error,
            "UNKNOWN_CLIP",
            id,
            format!("no clip '{id}'"),
        )]);
    };
    c.transform = c.transform.as_ref().map(|t| Transform {
        crop: t.crop,
        ..Transform::default()
    });
    (c.fade_in, c.fade_out) = (Time::ZERO, Time::ZERO);
    *c.keys = Default::default();
    let len = fps.frames_to_time(c.frames(fps));
    // Nothing else of the project: its other clips cannot keep this one from being planned.
    let asset = c.asset.clone();
    p.clips.retain(|k, _| k == id);
    p.assets.retain(|k, _| *k == asset);
    p.timeline = Default::default();
    p.sequences.clear();
    p.annotations.clear();
    p.markers.clear();
    p.titles.clear();
    p.subtitles = None;
    p.settings.look = None;
    if overlay {
        p.main_track_mut().items = vec![Item::Gap { duration: len }];
        p.overlay_track_mut("V2").items = vec![Item::Placed {
            clip: id.to_string(),
            at: Time::ZERO,
        }];
    } else {
        p.main_track_mut().items = vec![Item::Clip {
            clip: id.to_string(),
        }];
    }
    plan(&p, Some(range))
}

/// How a source's pictures must be converted to the timeline's SDR BT.709 frames.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SourcePicture {
    /// Display size when it differs from the decoded frame size (non-square pixels): frames
    /// are stretched to it before fitting.
    pub stretch: Option<(u32, u32)>,
    /// HDR transfer to tone-map from: `smpte2084` (PQ) or `arib-std-b67` (HLG).
    pub hdr: Option<String>,
    /// BT.601 values, converted to the BT.709 matrix: tagged `bt470bg`/`smpte170m`, or
    /// untagged at standard definition (narrower than 1280 and at most 576 lines, the size
    /// rule players apply to untagged video; larger untagged video is taken as BT.709).
    pub bt601: bool,
    /// Full-range (`pc`, or a `yuvj*` format) values, converted to limited (`tv`) range.
    pub full_range: bool,
}

/// HDR transfers Cinecut tone-maps to SDR.
pub const HDR_TRANSFERS: &[&str] = &["smpte2084", "arib-std-b67"];

/// The conversion a source's pictures need (from its probed metadata).
pub fn source_picture(a: &crate::project::Asset) -> SourcePicture {
    let Some(v) = a.media.video.as_ref() else {
        return SourcePicture::default();
    };
    let quarter = v.rotation.rem_euclid(180) == 90;
    let decoded = if quarter {
        (v.height, v.width)
    } else {
        (v.width, v.height)
    };
    let display = (v.display_width, v.display_height);
    SourcePicture {
        stretch: (display != decoded && display.0 > 0 && display.1 > 0).then_some(display),
        hdr: v
            .color_transfer
            .clone()
            .filter(|t| HDR_TRANSFERS.contains(&t.as_str())),
        bt601: match v.color_space.as_deref() {
            Some(m) => matches!(m, "bt470bg" | "smpte170m"),
            None => v.width < 1280 && v.height <= 576,
        },
        full_range: v.color_range.as_deref() == Some("pc")
            || v.pix_fmt.as_deref().is_some_and(|f| f.starts_with("yuvj")),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SegmentSource {
    Media {
        asset: String,
        path: String,
        /// Source time of the segment's first frame.
        src_in: Time,
        has_audio: bool,
        picture: SourcePicture,
    },
    /// Black video and silence.
    Gap,
}

/// A title clipped to the plan range. Fades are defined on its full length; `head` frames at
/// its start are skipped when the range begins inside it.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedTitle {
    pub id: String,
    pub text: String,
    pub pos: TitlePos,
    pub style: crate::text::TextStyle,
    pub total_frames: i64,
    pub head: i64,
    /// Frames shown.
    pub frames: i64,
    /// Output frame of the first shown frame.
    pub offset: i64,
    pub fade_in_frames: i64,
    pub fade_out_frames: i64,
}

/// An overlay item clipped to the plan range. Like titles, its alpha fades are defined on its
/// full length and `head` frames at its start are skipped when the range begins inside it.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedOverlay {
    pub track: String,
    pub clip: String,
    pub path: String,
    /// Source time of the item's first frame (not of the first rendered frame).
    pub src_in: Time,
    /// Display size of the source picture (what the decoder presents).
    pub src_size: (u32, u32),
    pub transform: Transform,
    pub total_frames: i64,
    pub head: i64,
    /// Frames shown.
    pub frames: i64,
    /// Output frame of the first shown frame.
    pub offset: i64,
    pub fade_in_frames: i64,
    pub fade_out_frames: i64,
    pub speed: Speed,
    /// Seeking into the item is frame-exact (normal speed, source at the timeline rate).
    pub seekable: bool,
    pub picture: SourcePicture,
    /// Scale, position and opacity keyframes at item-local times.
    pub keys: Keys,
    /// The clip's grade and LUT (`None` when it has effects: then it comes before them, see
    /// `Paint::look`).
    pub look: Option<crate::look::Look>,
    /// The picture to show instead of the source's (a drawing or effects); its sound comes
    /// from the source.
    pub paint: Option<Box<Paint>>,
}

/// Seeking a source to a timeline frame lands on the frame a full render shows there only at
/// normal speed with a constant-rate source at the timeline rate.
fn seekable(project: &Project, asset: &str, speed: Speed) -> bool {
    let fps = project.settings.fps;
    speed.is_one()
        && project
            .assets
            .get(asset)
            .and_then(|a| a.media.video.as_ref())
            .is_some_and(|v| v.rate == fps && !v.vfr)
}

/// Master stage of the mix: one gain, then a sample-peak limiter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Master {
    pub gain_db: f64,
    pub limit_db: f64,
}

/// One positioned audio item, clipped to the plan range. The item's fades are defined on its
/// full length; `head` samples at its start are skipped when the range begins inside it, so
/// fades keep their exact shape in range renders.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioLayer {
    pub clip: String,
    pub asset: String,
    pub path: String,
    /// Source time of the item's first sample (not of the first rendered sample).
    pub src_in: Time,
    /// Full item length in samples.
    pub item_samples: i64,
    /// Samples skipped at the item start (non-zero when the range starts inside the item).
    pub head: i64,
    /// Samples rendered.
    pub samples: i64,
    /// Position of the first rendered sample, in samples from the plan start.
    pub offset: i64,
    pub fade_in_samples: i64,
    pub fade_out_samples: i64,
    pub gain_db: f64,
    /// Playback speed: `item_samples` of output come from `speed` times as much source.
    pub speed: Speed,
    /// Volume keyframes at item-local times (they replace `gain_db`).
    pub volume_keys: Vec<Key>,
}

/// FFmpeg inputs one render may open (one per segment, audio layer, overlay and title); longer
/// timelines are rendered in parts (`parts`).
pub const MAX_RENDER_INPUTS: usize = 300;

impl RenderPlan {
    pub fn duration(&self) -> Time {
        self.fps.frames_to_time(self.total_frames)
    }

    /// The inputs a render of this plan opens (gaps counted too: an upper bound).
    pub fn inputs(&self) -> usize {
        self.segments.len() + self.audio_layers.len() + self.overlays.len() + self.titles.len()
    }

    /// The pictures drawn before the render: the paints of its segments, then of its overlays.
    pub fn paints(&self) -> impl Iterator<Item = &Paint> {
        (self.segments.iter().filter_map(|s| s.paint.as_deref()))
            .chain(self.overlays.iter().filter_map(|o| o.paint.as_deref()))
    }

    /// [`RenderPlan::paints`], to change.
    pub fn paints_mut(&mut self) -> impl Iterator<Item = &mut Paint> {
        (self
            .segments
            .iter_mut()
            .filter_map(|s| s.paint.as_deref_mut()))
        .chain(
            self.overlays
                .iter_mut()
                .filter_map(|o| o.paint.as_deref_mut()),
        )
    }
}

/// Parts of a render for the part cache: boundaries at hard cuts on V1 chosen by the content
/// of the segment that starts there (about one cut in four), never more than `MAX_CACHE_PART`
/// apart, each part then split further if it needs more than `max_inputs`. A boundary depends
/// only on its own segment, so an edit changes the parts around it and leaves the plans of the
/// others — and their cached renders — as they were.
pub fn cache_parts(
    project: &Project,
    range: Option<(i64, i64)>,
    max_inputs: usize,
) -> Result<Vec<(i64, i64)>, Vec<Diagnostic>> {
    cache_parts_within(project, range, max_inputs, &|_| true)
}

/// `cache_parts`, with each part also accepted by `fits` (see `parts_within`).
pub fn cache_parts_within(
    project: &Project,
    range: Option<(i64, i64)>,
    max_inputs: usize,
    fits: &dyn Fn(&RenderPlan) -> bool,
) -> Result<Vec<(i64, i64)>, Vec<Diagnostic>> {
    let whole = plan(project, range)?;
    let (from, to) = (whole.start_frame, whole.start_frame + whole.total_frames);
    let max_frames = whole.fps.time_to_frames_floor(MAX_CACHE_PART).max(1);
    let mut bounds = vec![from];
    for s in &whole.segments {
        let at = s.timeline_start;
        if s.dissolve_in != 0 || at <= from || at >= to {
            continue;
        }
        let id = format!("{:?}|{:?}|{}|{:?}", s.clip, s.source, s.frames, s.speed);
        let last = *bounds.last().unwrap_or(&from);
        if crate::project::fnv1a64(id.as_bytes()).is_multiple_of(4) || at - last >= max_frames {
            bounds.push(at);
        }
    }
    bounds.push(to);
    let mut out = Vec::new();
    for w in bounds.windows(2) {
        out.extend(parts_within(project, Some((w[0], w[1])), max_inputs, fits)?);
    }
    Ok(out)
}

/// The longest part `cache_parts` makes without a content boundary.
pub const MAX_CACHE_PART: Time = Time(30 * crate::time::FLICKS);

/// Split the frame range `[from, to)` (`None` = the whole timeline) into consecutive parts
/// whose plans each open at most `max_inputs` inputs, so each can be rendered on its own and
/// the results joined. One part when the whole range fits. Parts end on hard cuts between V1
/// segments where possible (a part boundary inside a dissolve or a sped clip costs extra
/// decoding), otherwise on the last frame that fits. Input counts only grow with a range, so
/// each part is found by binary search.
pub fn parts(
    project: &Project,
    range: Option<(i64, i64)>,
    max_inputs: usize,
) -> Result<Vec<(i64, i64)>, Vec<Diagnostic>> {
    parts_within(project, range, max_inputs, &|_| true)
}

/// `parts`, with each part also accepted by `fits`: the renderer's limit on what one part may
/// need at once besides inputs (the room its painted pictures take). `fits` must only grow
/// stricter as a range grows. A part of one frame is taken even when `fits` refuses it.
pub fn parts_within(
    project: &Project,
    range: Option<(i64, i64)>,
    max_inputs: usize,
    fits: &dyn Fn(&RenderPlan) -> bool,
) -> Result<Vec<(i64, i64)>, Vec<Diagnostic>> {
    let whole = plan(project, range)?;
    let (from, to) = (whole.start_frame, whole.start_frame + whole.total_frames);
    if whole.inputs() <= max_inputs && fits(&whole) {
        return Ok(vec![(from, to)]);
    }
    let mut cuts: Vec<i64> = whole
        .segments
        .iter()
        .filter(|s| s.dissolve_in == 0)
        .map(|s| s.timeline_start)
        .filter(|&f| f > from && f < to)
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let accepted = |p: &RenderPlan| p.inputs() <= max_inputs && fits(p);
    let fits = |a: i64, b: i64| plan(project, Some((a, b))).is_ok_and(|p| accepted(&p));
    let mut out = Vec::new();
    let mut start = from;
    while start < to {
        if fits(start, to) {
            out.push((start, to));
            break;
        }
        let next: Vec<i64> = cuts.iter().copied().filter(|&c| c > start).collect();
        // How many of the next cuts still fit (a prefix).
        let (mut lo, mut hi) = (0, next.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if fits(start, next[mid]) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let end = if lo > 0 {
            next[lo - 1]
        } else {
            // Not even the next cut fits: end on the last frame that does, or after one frame
            // that only `fits` refuses.
            let one = plan(project, Some((start, start + 1)));
            if !one.as_ref().is_ok_and(|p| p.inputs() <= max_inputs) {
                return Err(vec![Diagnostic::new(
                    validate::Severity::Error,
                    "RENDER_TOO_COMPLEX",
                    "timeline",
                    format!(
                        "frame {start} alone needs more than {max_inputs} render inputs (segments, audio layers, overlays, titles)"
                    ),
                )]);
            }
            let (mut lo, mut hi) = (start + 1, next.first().copied().unwrap_or(to) - 1);
            if !one.as_ref().is_ok_and(accepted) {
                hi = lo;
            }
            while lo < hi {
                let mid = lo + (hi - lo + 1) / 2;
                if fits(start, mid) {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            lo
        };
        out.push((start, end));
        start = end;
    }
    Ok(out)
}

/// Build a plan for the frame range `[from, to)` of the timeline (`None` = whole timeline).
/// Fails with the structural errors when the project is invalid.
pub fn plan(project: &Project, range: Option<(i64, i64)>) -> Result<RenderPlan, Vec<Diagnostic>> {
    let diags = validate::validate(project);
    if validate::has_errors(&diags) {
        return Err(diags
            .into_iter()
            .filter(|d| d.severity == validate::Severity::Error)
            .collect());
    }
    let s = &project.settings;
    let fps = s.fps;
    let total = project.total_frames();
    let (from, to) = match range {
        Some((a, b)) => (a.clamp(0, total), b.clamp(0, total)),
        None => (0, total),
    };
    if to <= from {
        return Err(vec![Diagnostic::new(
            validate::Severity::Error,
            "EMPTY_RENDER",
            "timeline",
            if total == 0 {
                "timeline is empty".to_string()
            } else {
                format!("render range {from}..{to} contains no frames (timeline has {total})")
            },
        )]);
    }
    let layout = project.layout();
    // Never cut a dissolve: extend the rendered range to whole dissolves (they cannot overlap
    // each other, so one pass suffices).
    let (mut rf, mut rt) = (from, to);
    for t in layout
        .iter()
        .filter(|x| matches!(x.kind, PlacedKind::Transition { .. }))
    {
        if t.start < rf && rf < t.end() {
            rf = t.start;
        }
        if t.start < rt && rt < t.end() {
            rt = t.end();
        }
    }
    let sr = s.sample_rate;
    // Sample position of a timeline frame, relative to the first rendered frame.
    let pos = |k: i64| fps.frames_to_samples(k - rf, sr);
    let mut segments: Vec<Segment> = Vec::new();
    let mut dissolve: Option<(i64, i64, TransitionKind)> = None;
    for placed in &layout {
        if let PlacedKind::Transition { kind, .. } = placed.kind {
            // Rendered only when it lies wholly inside the range; then both clips do too.
            dissolve = (placed.start >= rf && placed.end() <= rt)
                .then(|| (placed.frames, pos(placed.end()) - pos(placed.start), kind));
            continue;
        }
        let a = placed.start.max(rf);
        let b = placed.end().min(rt);
        let (dissolve_in, dissolve_in_samples, transition) =
            dissolve.take().unwrap_or((0, 0, TransitionKind::Dissolve));
        if b <= a {
            continue;
        }
        let head = a - placed.start; // frames trimmed from the segment start
        let frames = b - a;
        // Sample counts from cumulative positions relative to the render start.
        let samples = pos(b) - pos(a);
        let mut skip = 0;
        let (source, clip, fade_in, fade_out, gain_db, mute, speed) = match &placed.kind {
            PlacedKind::Clip {
                clip,
                asset,
                src_in,
                speed,
                ..
            } => {
                let c = &project.clips[clip];
                let at = &project.assets[asset];
                let fi = fps.time_to_frames_round(c.fade_in);
                let fo = fps.time_to_frames_round(c.fade_out);
                // Fades keep their timeline position when a range cuts into the clip.
                let tail = placed.end() - b;
                let seek = if seekable(project, asset, *speed) {
                    head
                } else {
                    skip = head;
                    0
                };
                (
                    SegmentSource::Media {
                        asset: asset.clone(),
                        path: at.path.clone(),
                        src_in: src_in.saturating_add(fps.frames_to_time(seek)),
                        has_audio: at.media.audio.is_some(),
                        picture: source_picture(at),
                    },
                    Some(clip.clone()),
                    (fi - head).max(0),
                    (fo - tail).max(0),
                    if c.keys.volume.is_empty() {
                        c.gain_db
                    } else {
                        0.0
                    },
                    c.mute,
                    *speed,
                )
            }
            PlacedKind::Gap | PlacedKind::Transition { .. } => {
                (SegmentSource::Gap, None, 0, 0, 0.0, false, Speed::ONE)
            }
        };
        let volume_keys = clip
            .as_ref()
            .map(|id| project.clips[id].keys.volume.clone())
            .unwrap_or_default();
        let paint = clip
            .as_ref()
            .and_then(|id| paint_of(project, &project.clips[id]));
        let look = clip
            .as_ref()
            .filter(|_| paint.as_ref().is_none_or(|p| p.fx.is_empty()))
            .and_then(|id| project.clips[id].look.as_deref().cloned());
        segments.push(Segment {
            timeline_start: a,
            frames,
            samples,
            source,
            clip,
            fade_in_frames: fade_in.min(frames),
            fade_out_frames: fade_out.min(frames),
            gain_db,
            mute,
            dissolve_in,
            dissolve_in_samples,
            transition,
            speed,
            skip,
            skip_samples: fps.frames_to_samples(placed.start + skip, sr)
                - fps.frames_to_samples(placed.start, sr),
            volume_keys,
            key_offset: fps.frames_to_time(head),
            look,
            clip_frame: head,
            paint,
        });
    }
    let plan_start = fps.frames_to_samples(from, sr);
    let plan_end = fps.frames_to_samples(to, sr);
    let mut audio_layers = Vec::new();
    for x in project.audio_layout() {
        let c = &project.clips[&x.clip];
        if c.mute {
            continue;
        }
        let item_start = x.start.to_samples(sr);
        let item_end = x.end.to_samples(sr);
        let lo = item_start.max(plan_start);
        let hi = item_end.min(plan_end);
        if hi <= lo {
            continue;
        }
        let item_samples = item_end - item_start;
        audio_layers.push(AudioLayer {
            clip: x.clip.clone(),
            asset: x.asset.clone(),
            path: project.assets[&x.asset].path.clone(),
            src_in: x.src_in,
            item_samples,
            head: lo - item_start,
            samples: hi - lo,
            offset: lo - plan_start,
            fade_in_samples: c.fade_in.to_samples(sr).clamp(0, item_samples),
            fade_out_samples: c.fade_out.to_samples(sr).clamp(0, item_samples),
            gain_db: if c.keys.volume.is_empty() {
                c.gain_db
            } else {
                0.0
            },
            speed: c.speed,
            volume_keys: c.keys.volume.clone(),
        });
    }
    let mut overlays = Vec::new();
    for x in project.overlay_layout() {
        let (lo, hi) = (x.start.max(from), x.end().min(to));
        if hi <= lo {
            continue;
        }
        let c = &project.clips[&x.clip];
        let a = &project.assets[&x.asset];
        let fi = fps.time_to_frames_round(c.fade_in).clamp(0, x.frames);
        let fo = fps.time_to_frames_round(c.fade_out).clamp(0, x.frames);
        let paint = paint_of(project, c);
        overlays.push(PlannedOverlay {
            track: x.track.clone(),
            clip: x.clip.clone(),
            path: a.path.clone(),
            src_in: x.src_in,
            src_size: if paint.is_some() {
                (s.width, s.height)
            } else {
                project.source_size(c).unwrap_or((s.width, s.height))
            },
            transform: Transform {
                crop: if c.fx.is_empty() {
                    c.transform.unwrap_or_default().crop
                } else {
                    [0.0; 4]
                },
                ..c.transform.unwrap_or_default()
            },
            total_frames: x.frames,
            head: lo - x.start,
            frames: hi - lo,
            offset: lo - from,
            fade_in_frames: fi,
            fade_out_frames: fo,
            speed: c.speed,
            seekable: seekable(project, &x.asset, c.speed),
            picture: source_picture(a),
            keys: Keys {
                volume: Vec::new(),
                ..(*c.keys).clone()
            },
            look: (c.look.as_deref().cloned()).filter(|_| c.fx.is_empty()),
            paint,
        });
        // Its sound: the same frames in cumulative sample positions, faded on the full item.
        if c.mute || a.media.audio.is_none() {
            continue;
        }
        let sample = |k: i64| fps.frames_to_samples(k, sr);
        let item_start = sample(x.start);
        let item_samples = sample(x.end()) - item_start;
        audio_layers.push(AudioLayer {
            clip: x.clip.clone(),
            asset: x.asset.clone(),
            path: a.path.clone(),
            src_in: x.src_in,
            item_samples,
            head: sample(lo) - item_start,
            samples: sample(hi) - sample(lo),
            offset: sample(lo) - plan_start,
            fade_in_samples: sample(fi).clamp(0, item_samples),
            fade_out_samples: sample(fo).clamp(0, item_samples),
            gain_db: if c.keys.volume.is_empty() {
                c.gain_db
            } else {
                0.0
            },
            speed: c.speed,
            volume_keys: c.keys.volume.clone(),
        });
    }
    let mut titles = Vec::new();
    for x in project.title_layout() {
        let t = &project.titles[&x.title];
        let (lo, hi) = (x.start.max(from), (x.start + x.frames).min(to));
        if hi <= lo {
            continue;
        }
        titles.push(PlannedTitle {
            id: t.id.clone(),
            text: t.text.clone(),
            pos: t.pos,
            style: t.style.clone(),
            total_frames: x.frames,
            head: lo - x.start,
            frames: hi - lo,
            offset: lo - from,
            fade_in_frames: fps.time_to_frames_round(t.fade_in).clamp(0, x.frames),
            fade_out_frames: fps.time_to_frames_round(t.fade_out).clamp(0, x.frames),
        });
    }
    // Burned-in subtitle cues draw like titles, on top of them, without fades.
    if let Some(st) = project.subtitles.as_ref().filter(|st| st.burn) {
        for (i, c) in st.cues.iter().enumerate() {
            let start = fps.time_to_frames_round(c.start);
            let end = fps.time_to_frames_round(c.end);
            let (lo, hi) = (start.max(from), end.min(to));
            if hi <= lo {
                continue;
            }
            titles.push(PlannedTitle {
                id: format!("cue{}", i + 1),
                text: c.text.clone(),
                pos: st.pos,
                style: st.style.clone(),
                total_frames: end - start,
                head: lo - start,
                frames: hi - lo,
                offset: lo - from,
                fade_in_frames: 0,
                fade_out_frames: 0,
            });
        }
    }
    Ok(RenderPlan {
        width: s.width,
        height: s.height,
        fps,
        sample_rate: s.sample_rate,
        start_frame: from,
        total_frames: to - from,
        total_samples: fps.frames_to_samples(to - from, s.sample_rate),
        pre_roll: from - rf,
        post_roll: rt - to,
        pre_roll_samples: pos(from),
        segments,
        audio_layers,
        overlays,
        titles,
        master: None,
        look: s.look.clone(),
        content_id: project.content_id(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Asset, Clip, Item, MediaInfo, VideoInfo};

    fn project() -> Project {
        let mut p = Project::new("plan");
        p.settings.fps = Rate::new(30000, 1001).unwrap();
        p.assets.insert(
            "a".into(),
            Asset {
                id: "a".into(),
                path: "/m/a.mp4".into(),
                fingerprint: "f".into(),
                drawing: None,
                media: MediaInfo {
                    container: "mp4".into(),
                    duration: Time::from_secs(60),
                    start: Time::ZERO,
                    size_bytes: 1,
                    bit_rate: None,
                    video: Some(VideoInfo {
                        codec: "h264".into(),
                        width: 1920,
                        height: 1080,
                        display_width: 1920,
                        display_height: 1080,
                        rotation: 0,
                        rate: Rate::new(30000, 1001).unwrap(),
                        vfr: false,
                        duration: Some(Time::from_secs(60)),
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
            },
        );
        let mut c1 = Clip::new("c1", "a", Time::from_secs(1), Time::from_secs(3));
        c1.fade_in = Time::from_millis(500);
        p.clips.insert("c1".into(), c1);
        p.clips.insert(
            "c2".into(),
            Clip::new(
                "c2",
                "a",
                Time::from_secs(10),
                Time::parse_secs("11.5").unwrap(),
            ),
        );
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip { clip: "c2".into() },
        ];
        p
    }

    #[test]
    fn source_pictures_need_the_conversions_their_metadata_says() {
        let p = project();
        let base = p.assets["a"].clone();
        let with = |f: &dyn Fn(&mut VideoInfo)| {
            let mut a = base.clone();
            f(a.media.video.as_mut().unwrap());
            source_picture(&a)
        };
        assert_eq!(
            with(&|_| {}),
            SourcePicture::default(),
            "untagged HD is BT.709"
        );
        let sd = with(&|v| {
            (v.width, v.height, v.display_width, v.display_height) = (720, 576, 720, 576)
        });
        assert!(sd.bt601 && sd.stretch.is_none(), "untagged SD is BT.601");
        let tagged = with(&|v| {
            (v.width, v.height, v.display_width, v.display_height) = (720, 576, 1024, 576);
            v.color_space = Some("bt709".into());
        });
        assert_eq!((tagged.bt601, tagged.stretch), (false, Some((1024, 576))));
        assert!(with(&|v| v.color_space = Some("smpte170m".into())).bt601);
        assert!(with(&|v| v.color_range = Some("pc".into())).full_range);
        assert!(with(&|v| v.pix_fmt = Some("yuvj420p".into())).full_range);
        let hlg = with(&|v| v.color_transfer = Some("arib-std-b67".into()));
        assert_eq!(hlg.hdr.as_deref(), Some("arib-std-b67"));
        assert!(
            with(&|v| v.color_transfer = Some("bt709".into()))
                .hdr
                .is_none()
        );
        // A phone clip rotated a quarter turn: decoders present it upright, nothing to stretch.
        let rotated = with(&|v| {
            v.rotation = -90;
            (v.display_width, v.display_height) = (1080, 1920);
        });
        assert!(rotated.stretch.is_none());
    }

    #[test]
    fn long_ranges_split_into_parts_that_fit() {
        let mut p = project();
        // 40 one-second clips; every plan of a range opens one input per clip it touches.
        let items: Vec<Item> = (0..40)
            .map(|i| {
                let id = format!("k{i}");
                p.clips.insert(
                    id.clone(),
                    Clip::new(&id, "a", Time::from_secs(i), Time::from_secs(i + 1)),
                );
                Item::Clip { clip: id }
            })
            .collect();
        p.main_track_mut().items = items;
        let whole = plan(&p, None).unwrap();
        assert_eq!(whole.inputs(), 40);
        assert_eq!(parts(&p, None, 40).unwrap(), vec![(0, whole.total_frames)]);
        let ps = parts(&p, None, 12).unwrap();
        assert_eq!(ps.len(), 4, "{ps:?}");
        assert_eq!((ps[0].0, ps[3].1), (0, whole.total_frames));
        for w in ps.windows(2) {
            assert_eq!(w[0].1, w[1].0, "consecutive");
        }
        let cuts: Vec<i64> = whole.segments.iter().map(|s| s.timeline_start).collect();
        for &(a, b) in &ps {
            assert!(plan(&p, Some((a, b))).unwrap().inputs() <= 12);
            assert!(cuts.contains(&a), "parts start on cuts");
        }
        // A part of one clip that is too long to fit ends on a frame instead.
        let ps = parts(&p, Some((10, 200)), 2).unwrap();
        assert!(
            ps.iter()
                .all(|&(a, b)| plan(&p, Some((a, b))).unwrap().inputs() <= 2)
        );
        assert_eq!((ps[0].0, ps.last().unwrap().1), (10, 200));
        assert_eq!(
            parts(&p, None, 0).unwrap_err()[0].code,
            "RENDER_TOO_COMPLEX"
        );
    }

    #[test]
    fn full_plan_sums_exactly() {
        let p = project();
        let plan = plan(&p, None).unwrap();
        assert_eq!(plan.segments.len(), 3);
        let frames: i64 = plan.segments.iter().map(|s| s.frames).sum();
        let samples: i64 = plan.segments.iter().map(|s| s.samples).sum();
        assert_eq!(frames, plan.total_frames);
        assert_eq!(samples, plan.total_samples);
        assert_eq!(plan.segments[0].fade_in_frames, 15);
        // 2 s at 29.97 = 59.94 frames -> 60.
        assert_eq!(plan.segments[0].frames, 60);
    }

    #[test]
    fn range_plan_trims_segments_and_fades() {
        let p = project();
        let plan = plan(&p, Some((10, 100))).unwrap();
        assert_eq!(plan.start_frame, 10);
        assert_eq!(plan.total_frames, 90);
        let first = &plan.segments[0];
        assert_eq!(first.frames, 50);
        assert_eq!(first.fade_in_frames, 5, "fade keeps its timeline position");
        match &first.source {
            SegmentSource::Media { src_in, .. } => assert_eq!(
                *src_in,
                Time::from_secs(1).saturating_add(p.settings.fps.frames_to_time(10))
            ),
            SegmentSource::Gap => panic!("expected media"),
        }
        assert_eq!(plan.segments.iter().map(|s| s.frames).sum::<i64>(), 90);
    }

    #[test]
    fn audio_layers_have_exact_sample_offsets() {
        use crate::project::{AudioInfo, Track, TrackKind};
        let mut p = project();
        // Timeline at 29.97 fps: c1 (60f) + gap (30f) + c2 (45f) = 135 frames = 216,216 samples.
        let mut song = p.assets["a"].clone();
        song.id = "song".into();
        song.path = "/m/song.m4a".into();
        song.media.video = None;
        song.media.audio = Some(AudioInfo {
            codec: "aac".into(),
            sample_rate: 44100,
            channels: 2,
            layout: None,
            duration: Some(Time::from_secs(60)),
        });
        p.assets.insert("song".into(), song);
        let mut bed = Clip::new("bed", "song", Time::from_secs(10), Time::from_secs(14));
        bed.gain_db = -18.0;
        bed.fade_in = Time::from_secs(1);
        bed.fade_out = Time::from_millis(500);
        p.clips.insert("bed".into(), bed);
        p.timeline.tracks.push(Track {
            id: "A2".into(),
            kind: TrackKind::Audio,
            items: vec![Item::Placed {
                clip: "bed".into(),
                at: Time::parse_secs("1.5").unwrap(),
            }],
        });
        let full = plan(&p, None).unwrap();
        assert_eq!(full.audio_layers.len(), 1);
        let l = &full.audio_layers[0];
        assert_eq!(full.total_samples, 216_216);
        assert_eq!(
            (l.offset, l.head, l.samples, l.item_samples),
            (72_000, 0, 216_216 - 72_000, 192_000),
            "1.5 s offset, 4 s long at 48 kHz, cut at the timeline end"
        );
        assert_eq!((l.fade_in_samples, l.fade_out_samples), (48_000, 24_000));
        assert_eq!((l.src_in, l.gain_db), (Time::from_secs(10), -18.0));

        // Range starting inside the item: the head is skipped, fades stay on the full item.
        let r = plan(&p, Some((90, 120))).unwrap();
        let start = p.settings.fps.frames_to_time(90).to_samples(48_000);
        let l = &r.audio_layers[0];
        assert_eq!(l.offset, 0);
        assert_eq!(l.head, start - 72_000);
        assert_eq!(
            l.samples, r.total_samples,
            "the item covers the whole range"
        );
        assert_eq!(l.item_samples, 192_000);

        // A range that ends before the item contributes no layer; a muted item neither.
        assert!(plan(&p, Some((0, 30))).unwrap().audio_layers.is_empty());
        p.clips.get_mut("bed").unwrap().mute = true;
        assert!(plan(&p, None).unwrap().audio_layers.is_empty());
    }

    #[test]
    fn dissolves_overlap_segments_and_extend_ranges() {
        use crate::project::TransitionKind;
        let mut p = project();
        // 29.97 fps: c1 60f, dissolve 15f, c2 45f (gap removed) = 90 frames.
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            Item::Transition {
                kind: TransitionKind::Dissolve,
                duration: Time::from_millis(500),
            },
            Item::Clip { clip: "c2".into() },
        ];
        let fps = p.settings.fps;
        let full = plan(&p, None).unwrap();
        assert_eq!(full.total_frames, 90);
        assert_eq!(
            (full.pre_roll, full.post_roll, full.pre_roll_samples),
            (0, 0, 0)
        );
        let [a, b] = [&full.segments[0], &full.segments[1]];
        assert_eq!((a.frames, a.dissolve_in), (60, 0));
        assert_eq!((b.timeline_start, b.frames, b.dissolve_in), (45, 45, 15));
        assert_eq!(
            b.dissolve_in_samples,
            fps.frames_to_samples(60, 48_000) - fps.frames_to_samples(45, 48_000)
        );
        let frames: i64 = full.segments.iter().map(|s| s.frames - s.dissolve_in).sum();
        let samples: i64 = full
            .segments
            .iter()
            .map(|s| s.samples - s.dissolve_in_samples)
            .sum();
        assert_eq!((frames, samples), (full.total_frames, full.total_samples));

        // A range starting inside the dissolve renders all of it and trims 5 frames.
        let r = plan(&p, Some((50, 80))).unwrap();
        assert_eq!((r.start_frame, r.total_frames), (50, 30));
        assert_eq!((r.pre_roll, r.post_roll), (5, 0));
        assert_eq!(r.pre_roll_samples, fps.frames_to_samples(5, 48_000));
        assert_eq!(
            r.segments[0].frames, 15,
            "the tail of c1 under the dissolve"
        );
        assert_eq!(r.segments[1].dissolve_in, 15);
        // A range ending inside the dissolve renders all of it and trims the end.
        let r = plan(&p, Some((10, 50))).unwrap();
        assert_eq!((r.pre_roll, r.post_roll), (0, 10));
        assert_eq!(
            r.segments[1].frames, 15,
            "the head of c2 under the dissolve"
        );
        // A range starting exactly at the end of the dissolve has no dissolve.
        let r = plan(&p, Some((60, 90))).unwrap();
        assert_eq!(r.segments.len(), 1);
        assert_eq!((r.segments[0].dissolve_in, r.pre_roll), (0, 0));
    }

    #[test]
    fn titles_are_clipped_to_the_range_with_full_length_fades() {
        use crate::project::{Title, TitlePos};
        let mut p = project();
        p.titles.insert(
            "t".into(),
            Title {
                id: "t".into(),
                text: "Hi".into(),
                dur: Time::from_secs(1),
                pos: TitlePos::Bottom,
                style: crate::text::TextStyle::new(0.07, [255; 4], None),
                fade_in: Time::from_millis(200),
                fade_out: Time::from_millis(200),
            },
        );
        p.text_track_mut().items.push(Item::Title {
            title: "t".into(),
            at: Time::from_millis(500),
        });
        // 29.97 fps: starts at frame round(14.985) = 15, 30 frames, fades of 6 frames.
        let full = plan(&p, None).unwrap();
        let t = &full.titles[0];
        assert_eq!(
            (t.offset, t.head, t.frames, t.total_frames),
            (15, 0, 30, 30)
        );
        assert_eq!((t.fade_in_frames, t.fade_out_frames), (6, 6));
        let r = plan(&p, Some((20, 100))).unwrap();
        let t = &r.titles[0];
        assert_eq!((t.offset, t.head, t.frames, t.total_frames), (0, 5, 25, 30));
        assert!(plan(&p, Some((50, 100))).unwrap().titles.is_empty());
    }

    #[test]
    fn overlays_are_clipped_to_the_range_with_their_sound() {
        use crate::project::{AudioInfo, Transform};
        let mut p = project();
        // 29.97 fps timeline: c1 60f + gap 30f + c2 45f = 135 frames.
        let mut a = p.assets["a"].clone();
        a.media.audio = Some(AudioInfo {
            codec: "aac".into(),
            sample_rate: 48000,
            channels: 2,
            layout: None,
            duration: None,
        });
        p.assets.insert("a".into(), a);
        let mut pip = Clip::new("pip", "a", Time::from_secs(20), Time::from_secs(21));
        pip.transform = Some(Transform {
            scale: 0.5,
            ..Transform::default()
        });
        pip.fade_in = Time::from_millis(200);
        pip.gain_db = -6.0;
        p.clips.insert("pip".into(), pip);
        p.overlay_track_mut("V2").items.push(Item::Placed {
            clip: "pip".into(),
            at: Time::from_secs(1),
        });
        // Starts at frame round(29.97) = 30, 1 s = round(29.97) = 30 frames, fade 6 frames.
        let fps = p.settings.fps;
        let full = plan(&p, None).unwrap();
        let o = &full.overlays[0];
        assert_eq!(
            (o.offset, o.head, o.frames, o.total_frames),
            (30, 0, 30, 30)
        );
        assert_eq!((o.fade_in_frames, o.fade_out_frames), (6, 0));
        assert_eq!(
            (o.src_in, o.src_size, o.transform.scale),
            (Time::from_secs(20), (1920, 1080), 0.5)
        );
        assert_eq!(o.path, "/m/a.mp4");
        // Its sound follows the cumulative sample positions of its frames.
        let l = &full.audio_layers[0];
        let s = |k| fps.frames_to_samples(k, 48_000);
        assert_eq!(
            (l.offset, l.head, l.samples, l.item_samples),
            (s(30), 0, s(60) - s(30), s(60) - s(30))
        );
        assert_eq!((l.fade_in_samples, l.gain_db), (s(6), -6.0));

        // A range starting inside it skips the head; fades stay on the full item.
        let r = plan(&p, Some((40, 100))).unwrap();
        let o = &r.overlays[0];
        assert_eq!((o.offset, o.head, o.frames), (0, 10, 20));
        let l = &r.audio_layers[0];
        assert_eq!(
            (l.offset, l.head, l.samples),
            (0, s(40) - s(30), s(60) - s(40))
        );
        // Outside the range: nothing; muted: picture without sound.
        assert!(plan(&p, Some((60, 100))).unwrap().overlays.is_empty());
        p.clips.get_mut("pip").unwrap().mute = true;
        let m = plan(&p, None).unwrap();
        assert_eq!((m.overlays.len(), m.audio_layers.len()), (1, 0));
    }

    #[test]
    fn ranges_inside_sped_or_resampled_clips_decode_from_the_clip_start() {
        use crate::time::Speed;
        let mut p = project();
        // The asset runs at 29.97 like the timeline: seeking into c1 is exact.
        let r = plan(&p, Some((10, 100))).unwrap();
        let s0 = &r.segments[0];
        assert_eq!((s0.skip, s0.skip_samples, s0.speed), (0, 0, Speed::ONE));
        // At 2x the range decodes c1 from its start and drops 10 frames after resampling.
        p.clips.get_mut("c1").unwrap().speed = Speed::new(2, 1).unwrap();
        p.clips.get_mut("c1").unwrap().fade_in = Time::ZERO;
        let fps = p.settings.fps;
        let r = plan(&p, Some((10, 25))).unwrap();
        let s0 = &r.segments[0];
        match &s0.source {
            SegmentSource::Media { src_in, .. } => assert_eq!(*src_in, Time::from_secs(1)),
            SegmentSource::Gap => panic!("expected media"),
        }
        assert_eq!(
            (s0.skip, s0.skip_samples, s0.frames, s0.speed),
            (
                10,
                fps.frames_to_samples(10, 48_000),
                15,
                Speed::new(2, 1).unwrap()
            )
        );
        // A source at another rate (25 fps) at normal speed: the same.
        p.clips.get_mut("c1").unwrap().speed = Speed::ONE;
        p.assets
            .get_mut("a")
            .unwrap()
            .media
            .video
            .as_mut()
            .unwrap()
            .rate = Rate::fps(25);
        assert_eq!(plan(&p, Some((10, 25))).unwrap().segments[0].skip, 10);
        // A whole render never skips.
        assert!(plan(&p, None).unwrap().segments.iter().all(|s| s.skip == 0));
    }

    #[test]
    fn keyframes_reach_segments_layers_and_overlays() {
        use crate::project::Key;
        let mut p = project();
        let keys = vec![
            Key::new(Time::ZERO, -20.0),
            Key::new(Time::from_secs(1), 0.0),
        ];
        let c1 = p.clips.get_mut("c1").unwrap();
        c1.keys.volume = keys.clone();
        c1.gain_db = -6.0;
        let r = plan(&p, Some((10, 100))).unwrap();
        let s0 = &r.segments[0];
        assert_eq!(s0.volume_keys, keys);
        assert_eq!(
            (s0.key_offset, s0.gain_db),
            (p.settings.fps.frames_to_time(10), 0.0)
        );
        assert!(r.segments[1].volume_keys.is_empty(), "the gap has none");
        // An overlay carries its picture keys; its sound layer the volume keys.
        let mut pip = Clip::new("pip", "a", Time::ZERO, Time::from_secs(1));
        pip.keys.volume = keys.clone();
        pip.keys.opacity = vec![Key::new(Time::ZERO, 0.5)];
        p.clips.insert("pip".into(), pip);
        p.overlay_track_mut("V2").items.push(Item::Placed {
            clip: "pip".into(),
            at: Time::ZERO,
        });
        p.assets.get_mut("a").unwrap().media.audio = Some(crate::project::AudioInfo {
            codec: "aac".into(),
            sample_rate: 48_000,
            channels: 2,
            layout: None,
            duration: None,
        });
        let full = plan(&p, None).unwrap();
        let o = &full.overlays[0];
        assert!(o.keys.volume.is_empty() && o.keys.opacity.len() == 1);
        let l = full.audio_layers.iter().find(|l| l.clip == "pip").unwrap();
        assert_eq!((l.volume_keys.len(), l.gain_db), (2, 0.0));
    }

    #[test]
    fn invalid_or_empty_projects_do_not_plan() {
        let mut p = project();
        p.clips.get_mut("c2").unwrap().src_out = Time::from_secs(90);
        let err = plan(&p, None).unwrap_err();
        assert_eq!(err[0].code, "OUT_OF_RANGE");
        let empty = Project::new("e");
        assert_eq!(plan(&empty, None).unwrap_err()[0].code, "EMPTY_RENDER");
        assert_eq!(
            plan(&project(), Some((5, 5))).unwrap_err()[0].code,
            "EMPTY_RENDER"
        );
    }
}

//! `watch`: actual images (and audio views) of source footage, clips and the rendered timeline.
//!
//! Every frame carries a burned-in caption (tile number, asset/clip id, exact time) and the
//! text reply repeats the same mapping, so an agent can paste times straight into `trim()`.
//! Timeline views are taken from a real preview render of the current state, so they show
//! the composition (fit/letterbox, fades, gaps) rather than the sources. Drawings (a drawn
//! asset or clip), definitions of effects (`effect:name`, with their defaults, over a neutral
//! picture) and clips of footage with effects (the clip alone, its own picture as a render hands
//! it to its effects) are drawn directly, as renders draw them, on neutral grey where they are
//! transparent.

use crate::{Engine, ImageOut, Reply};
use cinecut_media::decode::{self, fit_size};
use cinecut_media::painted::{Rect, frame_len};
use cinecut_media::{CancelToken, Painters, Picture};
use cinecut_model::plan::{
    Paint, SourcePicture, clip_alone, effect_paint, paint_of, source_picture,
};
use cinecut_model::project::{Clip, Item, PlacedKind, Project, overlay_track_number};
use cinecut_model::time::{Rate, Speed, Time};
use cinecut_perception::encode::{self, Format};
use cinecut_perception::image::{ACCENT, Image};
use cinecut_perception::sheet::{Tile, auto_cols, contact_sheet};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const MAX_SHEET_FRAMES: u32 = 48;
pub const MAX_FRAMES_IMAGES: usize = 8;
const SHEET_MAX_W: u32 = 1600;
/// What shows through where a drawing is transparent.
const BACKDROP: u8 = 128;
/// How long `watch target="effect:name"` shows a definition.
const EFFECT_SECONDS: i64 = 3;
/// Frames of a clip with effects further apart than this are decoded in runs of their own
/// (when its footage can be seeked to a frame).
const PICTURE_GAP_SECONDS: i64 = 3;
/// The neutral picture under a definition that treats one: two greys (Y', limited range) in
/// squares of a ninth of the frame's height.
const NEUTRAL: [u8; 2] = [112, 136];

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WatchReq {
    /// Asset id, clip id, or "timeline".
    pub target: String,
    /// sheet (default) | shots | frames | audio
    pub mode: Option<String>,
    pub from: Option<Value>,
    pub to: Option<Value>,
    /// Frames per sheet (1..48).
    pub n: Option<u32>,
    /// Frame width in pixels.
    pub size: Option<u32>,
    /// Explicit times for mode=frames.
    pub times: Option<Vec<Value>>,
    /// jpeg (default) | png
    pub format: Option<String>,
}

/// A JSON number (seconds) or a string such as "12.4s", "500ms", "48f", "01:15.5".
pub fn time_arg(v: &Value, fps: Rate) -> Result<Time, String> {
    match v {
        Value::Number(n) => {
            let text = n.to_string();
            Time::parse_secs(&text).map_err(|e| e.0)
        }
        Value::String(s) => cinecut_lang::parse_time(s, fps),
        other => Err(format!(
            "expected a time like \"12.4s\" or 12.4, got {other}"
        )),
    }
}

/// What a watch request looks at.
enum Subject {
    /// Source footage: `[from, to)` in source time.
    Source {
        id: String,
        label: String,
        path: PathBuf,
        fingerprint: String,
        rate: Rate,
        dw: u32,
        dh: u32,
        /// How renders convert its pictures; frames are shown the same way.
        picture: SourcePicture,
        origin: Time,
        len: Time,
    },
    /// A drawing (a drawn asset, or a clip of one) or a definition with its defaults, drawn
    /// directly: frames of the clip.
    Drawn {
        /// The drawn asset, or `effect:name`.
        id: String,
        /// The clip, the asset or `effect:name`.
        label: String,
        /// What is shown, for the title.
        what: String,
        paint: Box<Paint>,
        len: Time,
        /// The definition treats a picture: the neutral one stands for it.
        neutral: bool,
    },
    /// A clip of footage with effects, alone: frames of the clip (timeline time from its first
    /// frame), its own picture through its effects.
    Painted {
        id: String,
        asset: String,
        fingerprint: String,
        src_in: Time,
        speed: Speed,
        frames: i64,
        len: Time,
        /// On V2..V9: with alpha, cropped, fitted into the frame and transparent around it.
        overlay: bool,
        /// Whose rules it is shown by ("V2", "V1", "V1, not placed").
        rules: String,
        effects: Vec<String>,
        /// The source's display size.
        display: (u32, u32),
        crop: [f64; 4],
    },
    Timeline,
}

struct Shot {
    t: Time,
    label: String,
    sub: Option<String>,
    meta: Value,
}

/// Frame-cache key of frames read from a proxy (`decode::Look::key` is 0 or a hash).
const PROXY_FRAMES: u64 = 1;

impl WatchReq {
    /// The rendered timeline is watched: needs a preview render (otherwise only sources are
    /// read, see `Engine::snapshot`).
    pub fn renders(&self) -> bool {
        self.target == "timeline"
    }
}

impl Engine {
    pub fn watch(&mut self, req: &WatchReq, cancel: &CancelToken) -> Reply {
        match self.watch_inner(req, cancel) {
            Ok(r) => r,
            Err(e) => Reply::err(format!("ERR {e}")),
        }
    }

    /// What `target` is. A clip of footage with effects is shown with them (`Painted`), but
    /// heard (`sound`) as its source.
    fn subject(&mut self, target: &str, sound: bool) -> Result<Subject, String> {
        if let Some(name) = target.strip_prefix("effect:") {
            return self.effect_subject(name);
        }
        let p = self.project();
        if target == "timeline" {
            return Ok(Subject::Timeline);
        }
        let source =
            |asset_id: &str, label: &str, from: Time, to: Time| -> Result<Subject, String> {
                let a = &p.assets[asset_id];
                let v = a.media.video.as_ref();
                Ok(Subject::Source {
                    id: asset_id.to_string(),
                    label: label.to_string(),
                    path: PathBuf::from(&a.path),
                    fingerprint: a.fingerprint.clone(),
                    rate: v.map(|v| v.rate).unwrap_or(Rate::fps(30)),
                    dw: v.map(|v| v.display_width).unwrap_or(0),
                    dh: v.map(|v| v.display_height).unwrap_or(0),
                    picture: source_picture(a),
                    origin: from,
                    len: to.saturating_sub(from),
                })
            };
        // A drawing: a clip of it, or a clip over the whole drawn asset.
        let drawn = match (p.assets.get(target), p.clips.get(target)) {
            (Some(a), _) if a.is_drawn() => {
                Some((a, Clip::new("", &a.id, Time::ZERO, a.media.duration)))
            }
            (None, Some(c)) => (p.assets.get(&c.asset))
                .filter(|a| a.is_drawn())
                .map(|a| (a, c.clone())),
            _ => None,
        };
        if let Some((a, clip)) = drawn {
            let paint = paint_of(p, &clip)
                .ok_or_else(|| format!("'{target}' is a drawing that cannot be drawn"))?;
            let what = a.drawing.as_deref().map(|d| d.label()).unwrap_or_default();
            return Ok(Subject::Drawn {
                id: a.id.clone(),
                label: target.to_string(),
                what: format!("drawing: {what}"),
                len: p.settings.fps.frames_to_time(paint.clip_frames),
                paint,
                neutral: false,
            });
        }
        if p.assets.contains_key(target) {
            let len = p.assets[target].media.duration;
            return source(target, target, Time::ZERO, len);
        }
        if !sound
            && let Some(c) = p.clips.get(target)
            && !c.fx.is_empty()
            && let Some(a) = p.assets.get(&c.asset)
            && let Some(v) = a.media.video.as_ref()
        {
            let fps = p.settings.fps;
            let frames = c.frames(fps);
            let (overlay, rules) = placement(p, target);
            return Ok(Subject::Painted {
                id: c.id.clone(),
                asset: a.id.clone(),
                fingerprint: a.fingerprint.clone(),
                src_in: c.src_in,
                speed: c.speed,
                frames,
                len: fps.frames_to_time(frames),
                overlay,
                rules,
                effects: c.fx.iter().map(|u| u.effect.clone()).collect(),
                display: (v.display_width, v.display_height),
                crop: (c.transform.as_ref())
                    .filter(|_| overlay)
                    .map_or([0.0; 4], |t| t.crop),
            });
        }
        if let Some(c) = p.clips.get(target) {
            return source(&c.asset, &c.id, c.src_in, c.src_out);
        }
        let mut known: Vec<&str> = vec!["timeline"];
        known.extend(p.assets.keys().map(|s| s.as_str()));
        known.extend(p.clips.keys().map(|s| s.as_str()));
        Err(format!(
            "unknown target '{target}' (targets: {})",
            known.join(", ")
        ))
    }

    /// `effect:name`: the definition with its defaults, over `EFFECT_SECONDS`.
    fn effect_subject(&mut self, name: &str) -> Result<Subject, String> {
        let Some(def) = self.project().effects.get(name).cloned() else {
            let names: Vec<String> = self.project().effects.keys().cloned().collect();
            return Err(format!(
                "no effect '{name}' (effects: {})",
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            ));
        };
        let fx = (self.compiled.effect(&def))
            .map_err(|e| format!("effect {name} does not compile: {e}"))?;
        let missing: Vec<String> = (fx.params().iter())
            .filter(|p| p.default.is_none())
            .map(|p| format!("'{}'", p.name))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "effect:{name} cannot be shown with its defaults: {} {} none; give {} a default in the definition, or watch a clip that uses the effect",
                missing.join(", "),
                if missing.len() == 1 { "has" } else { "have" },
                if missing.len() == 1 { "it" } else { "them" }
            ));
        }
        let fps = self.project().settings.fps;
        let frames = fps.time_to_frames_round(Time::from_secs(EFFECT_SECONDS));
        let picture = fx.uses_picture();
        let paint = effect_paint(self.project(), name, frames, picture)
            .ok_or_else(|| format!("no effect '{name}'"))?;
        let defaults: Vec<String> = (fx.params().iter())
            .map(|p| format!("{}={}", p.name, p.default.as_deref().unwrap_or_default()))
            .collect();
        Ok(Subject::Drawn {
            id: format!("effect:{name}"),
            label: format!("effect:{name}"),
            what: format!(
                "{name}({}){}",
                defaults.join(", "),
                if picture {
                    " over a neutral picture"
                } else {
                    ""
                }
            ),
            len: fps.frames_to_time(frames),
            paint,
            neutral: picture,
        })
    }

    fn watch_inner(&mut self, req: &WatchReq, cancel: &CancelToken) -> Result<Reply, String> {
        let mode = req.mode.as_deref().unwrap_or("sheet");
        let fmt = match req.format.as_deref() {
            None | Some("jpeg") | Some("jpg") => Format::Jpeg,
            Some("png") => Format::Png,
            Some(o) => return Err(format!("unknown format '{o}' (jpeg, png)")),
        };
        let subject = self.subject(&req.target, mode == "audio")?;
        if let ("shots", Subject::Drawn { id, label, .. }) = (mode, &subject) {
            return Err(format!(
                "'{label}' is {} and has no shots; mode=\"sheet\" shows its frames",
                drawn_kind(id)
            ));
        }
        let fps = self.project().settings.fps;
        // Range within the subject: source time for sources (relative to a clip's in point
        // for clips), timeline time for the timeline.
        let (len, rate) = match &subject {
            Subject::Source { len, rate, .. } => (*len, *rate),
            Subject::Drawn { len, .. } | Subject::Painted { len, .. } => (*len, fps),
            Subject::Timeline => (self.project().duration(), fps),
        };
        if len.0 <= 0 {
            return Err("nothing to watch: the range is empty (is the timeline empty?)".into());
        }
        let from = req
            .from
            .as_ref()
            .map(|v| time_arg(v, fps))
            .transpose()?
            .unwrap_or(Time::ZERO)
            .max(Time::ZERO);
        let to = req
            .to
            .as_ref()
            .map(|v| time_arg(v, fps))
            .transpose()?
            .unwrap_or(len)
            .min(len);
        if to <= from {
            return Err(format!(
                "empty range {}..{} (length is {})",
                from.clock_short(),
                to.clock_short(),
                len.clock_short()
            ));
        }
        match mode {
            "sheet" | "shots" | "frames" => {
                self.watch_frames(req, mode, &subject, from, to, rate, fmt, cancel)
            }
            "audio" => self.watch_audio(req, &subject, from, to, fmt, cancel),
            other => Err(format!(
                "unknown mode '{other}' (sheet, shots, frames, audio)"
            )),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal dispatch with already-validated parts"
    )]
    fn watch_frames(
        &mut self,
        req: &WatchReq,
        mode: &str,
        subject: &Subject,
        from: Time,
        to: Time,
        rate: Rate,
        fmt: Format,
        cancel: &CancelToken,
    ) -> Result<Reply, String> {
        let fps = self.project().settings.fps;
        let snap_floor = |t: Time| rate.frames_to_time(rate.time_to_frames_floor(t));
        // 1. Decide sample times (relative to the subject range start).
        let mut picks: Vec<Shot> = Vec::new();
        let mut header_extra = String::new();
        let mut analysis_note = None;
        let mut per_pick: Option<Vec<std::path::PathBuf>> = None;
        match (mode, subject) {
            ("frames", _) => {
                let times = req.times.as_ref().ok_or("mode=frames needs times=[...]")?;
                if times.is_empty() {
                    return Err(format!(
                        "times lists no moments: give 1 to {MAX_FRAMES_IMAGES}, \
                         e.g. times=[\"1s\", \"2.5s\"]"
                    ));
                }
                if times.len() > MAX_FRAMES_IMAGES {
                    return Err(format!(
                        "times lists {} moments, at most {MAX_FRAMES_IMAGES} fit one call: \
                         split them, or use mode=\"sheet\" with n=",
                        times.len()
                    ));
                }
                for v in times {
                    let t = time_arg(v, fps)?;
                    picks.push(Shot {
                        t: snap_floor(t),
                        label: String::new(),
                        sub: None,
                        meta: Value::Null,
                    });
                }
            }
            (
                "shots",
                Subject::Source {
                    id,
                    fingerprint,
                    origin,
                    len,
                    ..
                },
            ) => {
                let asset_id = id.clone();
                if self.cache().video(fingerprint).is_none() {
                    analysis_note = Some(self.analyze(&asset_id, cancel)?);
                }
                let v = self
                    .cache()
                    .video(fingerprint)
                    .ok_or("video analysis unavailable")?;
                let in_range: Vec<_> = v
                    .shots
                    .iter()
                    .filter(|s| {
                        s.end > origin.saturating_add(from) && s.start < origin.saturating_add(to)
                    })
                    .filter(|s| s.start < origin.saturating_add(*len))
                    .collect();
                let max = req.n.unwrap_or(MAX_SHEET_FRAMES).clamp(1, MAX_SHEET_FRAMES) as usize;
                let step = in_range.len().div_ceil(max).max(1);
                if step > 1 {
                    header_extra = format!(" (every {step}th of {} shots)", in_range.len());
                }
                for s in in_range.iter().step_by(step) {
                    let rep = s.rep.max(*origin).min(
                        origin
                            .saturating_add(*len)
                            .saturating_sub(rate.frame_duration()),
                    );
                    picks.push(Shot {
                        t: rep.saturating_sub(*origin),
                        label: String::new(),
                        sub: Some(format!("shot {} {}-{}", s.n, s.start.clock_short(), s.end.clock_short())),
                        meta: json!({ "shot": s.n, "shot_start": s.start.clock_short(), "shot_end": s.end.clock_short(), "motion": s.motion, "luma": s.luma, "sharpness": s.sharpness }),
                    });
                }
            }
            (
                "shots",
                Subject::Painted {
                    asset,
                    fingerprint,
                    src_in,
                    speed,
                    len,
                    ..
                },
            ) => {
                // The shots of the source the clip shows, at their representative frames.
                if self.cache().video(fingerprint).is_none() {
                    analysis_note = Some(self.analyze(asset, cancel)?);
                }
                let v = (self.cache().video(fingerprint)).ok_or("video analysis unavailable")?;
                let (s0, s1) = (
                    src_in.saturating_add(speed.src(from)),
                    src_in.saturating_add(speed.src(to)),
                );
                let in_range: Vec<_> = (v.shots.iter())
                    .filter(|s| s.end > s0 && s.start < s1)
                    .collect();
                let max = req.n.unwrap_or(MAX_SHEET_FRAMES).clamp(1, MAX_SHEET_FRAMES) as usize;
                let step = in_range.len().div_ceil(max).max(1);
                if step > 1 {
                    header_extra = format!(" (every {step}th of {} shots)", in_range.len());
                }
                let last = len.saturating_sub(fps.frame_duration());
                for s in in_range.iter().step_by(step) {
                    let t = speed.timeline(s.rep.max(s0).saturating_sub(*src_in));
                    picks.push(Shot {
                        t: snap_floor(t.min(last)),
                        label: String::new(),
                        sub: Some(format!("shot {} {}-{}", s.n, s.start.clock_short(), s.end.clock_short())),
                        meta: json!({ "shot": s.n, "shot_start": s.start.clock_short(), "shot_end": s.end.clock_short(), "motion": s.motion, "luma": s.luma, "sharpness": s.sharpness }),
                    });
                }
                picks.dedup_by(|a, b| a.t == b.t);
            }
            ("shots", Subject::Timeline) => {
                // Storyboard: the middle frame of every timeline item in range.
                let layout = self.project().layout();
                let max = req.n.unwrap_or(MAX_SHEET_FRAMES).clamp(1, MAX_SHEET_FRAMES) as usize;
                let items: Vec<_> = layout
                    .iter()
                    .filter(|x| {
                        fps.frames_to_time(x.end()) > from && fps.frames_to_time(x.start) < to
                    })
                    .collect();
                let step = items.len().div_ceil(max).max(1);
                for x in items.iter().step_by(step) {
                    let mid = fps.frames_to_time(x.start + x.frames / 2);
                    picks.push(Shot {
                        t: mid,
                        label: String::new(),
                        sub: None,
                        meta: json!({ "item": x.index + 1 }),
                    });
                }
            }
            _ => {
                let n = req.n.unwrap_or(12).clamp(1, MAX_SHEET_FRAMES) as i64;
                let span = to.saturating_sub(from);
                for i in 0..n {
                    let t = Time(
                        from.0 + ((span.0 as i128 * (2 * i as i128 + 1)) / (2 * n as i128)) as i64,
                    );
                    picks.push(Shot {
                        t: snap_floor(t),
                        label: String::new(),
                        sub: None,
                        meta: Value::Null,
                    });
                }
                picks.dedup_by(|a, b| a.t == b.t);
            }
        }
        if picks.is_empty() {
            return Err("no frames in the requested range".into());
        }
        // A heavy source without a proxy: say how to make looking at it cheaper.
        let heavy_hint = match &subject {
            Subject::Source { id, .. } | Subject::Painted { asset: id, .. } => self.project().assets.get(id).and_then(|a| {
                (crate::proxy::is_heavy(a) && self.proxy_of(a).is_none()).then(|| {
                    format!("note: '{id}' is decoded at full size; inspect q=proxy id={id} makes a 720p proxy that watch, analysis and previews read instead")
                })
            }),
            Subject::Drawn { .. } | Subject::Timeline => None,
        };
        // 2. Resolve the file to decode and the label of every pick.
        let mut notes: Vec<String> = Vec::new();
        let (file, dw, dh, origin, source, title) = match subject {
            Subject::Source {
                id,
                label,
                path,
                fingerprint,
                dw,
                dh,
                picture,
                origin,
                ..
            } => {
                let shots = self.cache().video(fingerprint);
                for p in picks.iter_mut() {
                    let src = origin.saturating_add(p.t);
                    let shot_n = shots.as_ref().and_then(|v| {
                        v.shots
                            .iter()
                            .find(|s| src >= s.start && src < s.end)
                            .map(|s| s.n)
                    });
                    p.label = if label == id {
                        format!("{id} {}", src.clock_short())
                    } else {
                        format!("{label} +{}", p.t.clock_short())
                    };
                    if p.sub.is_none() {
                        p.sub = if label == id {
                            shot_n.map(|n| format!("shot {n}"))
                        } else {
                            Some(format!(
                                "{id} {}{}",
                                src.clock_short(),
                                shot_n.map(|n| format!(" shot {n}")).unwrap_or_default()
                            ))
                        };
                    }
                    let mut m = json!({ "source": id, "src": src.clock_short(), "src_s": src.as_secs_f64() });
                    if label != id {
                        m["clip"] = json!(label);
                        m["clip_offset"] = json!(p.t.clock_short());
                    }
                    if let Some(n) = shot_n {
                        m["shot"] = json!(n);
                    }
                    merge(&mut p.meta, m);
                }
                if *dw == 0 {
                    return Err(format!("'{id}' has no video stream; use mode=\"audio\""));
                }
                let name = Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let title = format!(
                    "{label} ({name}) {}-{} {mode}{header_extra}",
                    origin.saturating_add(from).clock_short(),
                    origin.saturating_add(to).clock_short()
                );
                (
                    path.clone(),
                    *dw,
                    *dh,
                    *origin,
                    Some((fingerprint.clone(), picture.clone())),
                    title,
                )
            }
            Subject::Drawn {
                id, label, what, ..
            } => {
                for p in picks.iter_mut() {
                    let frame = fps.time_to_frames_floor(p.t);
                    p.label = format!("{label} +{}", p.t.clock_short());
                    if p.sub.is_none() {
                        p.sub = Some(if label == id {
                            format!("frame {frame}")
                        } else {
                            format!("{id} frame {frame}")
                        });
                    }
                    let kind = if id.starts_with("effect:") {
                        "effect"
                    } else {
                        "drawing"
                    };
                    let mut m = json!({ kind: id, "t": p.t.clock_short(), "t_s": p.t.as_secs_f64(), "frame": frame });
                    if label != id {
                        m["clip"] = json!(label);
                    }
                    merge(&mut p.meta, m);
                }
                let (fw, fh) = (
                    self.project().settings.width,
                    self.project().settings.height,
                );
                let title = format!(
                    "{label} ({what}) {}-{} {mode}{header_extra}, drawn on grey",
                    from.clock_short(),
                    to.clock_short()
                );
                (PathBuf::new(), fw, fh, Time::ZERO, None, title)
            }
            Subject::Painted {
                id,
                asset,
                src_in,
                speed,
                overlay,
                rules,
                effects,
                ..
            } => {
                for p in picks.iter_mut() {
                    let frame = fps.time_to_frames_floor(p.t);
                    let src = src_in.saturating_add(speed.src(p.t));
                    p.label = format!("{id} +{}", p.t.clock_short());
                    if p.sub.is_none() {
                        p.sub = Some(format!("{asset} {} frame {frame}", src.clock_short()));
                    }
                    let m = json!({ "clip": id, "clip_offset": p.t.clock_short(), "frame": frame, "source": asset, "src": src.clock_short(), "src_s": src.as_secs_f64() });
                    merge(&mut p.meta, m);
                }
                let (fw, fh) = (
                    self.project().settings.width,
                    self.project().settings.height,
                );
                let title = format!(
                    "{id} with its effects ({}) as on {rules} {}-{} {mode}{header_extra}{}",
                    effects.join(", "),
                    from.clock_short(),
                    to.clock_short(),
                    if *overlay { ", drawn on grey" } else { "" }
                );
                notes.push(format!(
                    "the clip alone{}: the timeline's scale, position, opacity and fades are not in it (target=timeline shows them)",
                    if *overlay {
                        ", cropped and fitted into the frame"
                    } else {
                        ", fitted into the frame"
                    }
                ));
                (PathBuf::new(), fw, fh, Time::ZERO, None, title)
            }
            Subject::Timeline => {
                // Only the frames asked for are rendered: one range render when the picks are
                // close together, otherwise a one-frame render per pick (a sheet over a long
                // timeline would otherwise render all of it).
                let total = self.project().total_frames();
                let ks: Vec<i64> = picks
                    .iter()
                    .map(|p| fps.time_to_frames_floor(p.t).clamp(0, (total - 1).max(0)))
                    .collect();
                let (first, last) = (
                    ks.iter().copied().min().unwrap_or(0),
                    ks.iter().copied().max().unwrap_or(0),
                );
                let span = last - first + 1;
                // Short timelines are rendered whole (that preview is also the one `tx status`
                // reports as fresh).
                let short = total <= fps.time_to_frames_floor(Time::from_secs(20));
                let (path, origin) = if short || span <= (8 * ks.len() as i64).max(90) {
                    let range =
                        (!short && (first > 0 || last + 1 < total)).then_some((first, last + 1));
                    let (path, rendered) = self.ensure_preview(range, cancel)?;
                    if rendered {
                        analysis_note = Some(format!(
                            "rendered a preview of {} of the current revision",
                            match range {
                                Some((a, b)) => format!(
                                    "{}-{}",
                                    fps.frames_to_time(a).clock_short(),
                                    fps.frames_to_time(b).clock_short()
                                ),
                                None => "all".into(),
                            }
                        ));
                    }
                    (path, Time(-fps.frames_to_time(range.map_or(0, |r| r.0)).0))
                } else {
                    let mut files = Vec::new();
                    let mut rendered = 0;
                    for &k in &ks {
                        let (path, r) = self.ensure_preview(Some((k, k + 1)), cancel)?;
                        rendered += usize::from(r);
                        files.push(path);
                    }
                    if rendered > 0 {
                        analysis_note = Some(format!(
                            "rendered {rendered} single frames of the current revision"
                        ));
                    }
                    let first = files[0].clone();
                    per_pick = Some(files);
                    (first, Time::ZERO)
                };
                let project: Project = (**self.session_project()).clone();
                let overlays = project.overlay_layout();
                for p in picks.iter_mut() {
                    let frame = fps.time_to_frames_floor(p.t);
                    // Overlay clips drawn over this frame, bottom to top.
                    let over: Vec<&str> = overlays
                        .iter()
                        .filter(|o| frame >= o.start && frame < o.end())
                        .map(|o| o.clip.as_str())
                        .collect();
                    let (item, src) = match project.locate(frame) {
                        Some((placed, src)) => match &placed.kind {
                            PlacedKind::Clip { clip, asset, .. } => (
                                format!(
                                    "{clip}@{}",
                                    src.map(|s| s.clock_short()).unwrap_or_default()
                                ),
                                json!({ "clip": clip, "asset": asset, "src": src.map(|s| s.clock_short()), "item": placed.index + 1 }),
                            ),
                            PlacedKind::Gap => (
                                "gap".to_string(),
                                json!({ "gap": true, "item": placed.index + 1 }),
                            ),
                            PlacedKind::Transition { kind, from, to } => (
                                format!("{from}>{to}"),
                                json!({ "transition": kind.name(), "from": from, "to": to, "item": placed.index + 1 }),
                            ),
                        },
                        None => ("end".to_string(), Value::Null),
                    };
                    p.label = format!("T {}", p.t.clock_short());
                    p.sub = Some(over.iter().fold(item, |s, o| format!("{s} +{o}")));
                    if !over.is_empty() {
                        merge(&mut p.meta, json!({ "overlays": over }));
                    }
                    merge(
                        &mut p.meta,
                        json!({ "t": p.t.clock_short(), "t_s": p.t.as_secs_f64(), "frame": frame }),
                    );
                    merge(&mut p.meta, src);
                }
                let (pw, ph) = fit_size(project.settings.width, project.settings.height, 640, 640);
                let title = format!(
                    "timeline rev {} {}-{} {mode}",
                    self.rev(),
                    from.clock_short(),
                    to.clock_short()
                );
                (path, pw, ph, origin, None, title)
            }
        };
        // 3. Extract (cached per source frame) and compose.
        let single = mode == "frames";
        let n = picks.len() as u32;
        let default_w = if single {
            960
        } else if n <= 6 {
            400
        } else if n <= 12 {
            320
        } else if n <= 24 {
            240
        } else {
            160
        };
        let max_w = if single { 1280 } else { 640 };
        let want = req.size.unwrap_or(default_w).clamp(96, max_w);
        let (w, h) = fit_size(dw, dh, want, want);
        let times: Vec<Time> = picks.iter().map(|p| origin.saturating_add(p.t)).collect();
        // Source frames are converted as renders convert them (the preview render is BT.709
        // and tagged, so it needs nothing); a proxy is converted already and is read when the
        // frames fit into it.
        let proxy = source.as_ref().and_then(|(fp, _)| {
            let p = self.cache().media_path(fp).join(format!(
                "proxy-v{}.mp4",
                cinecut_media::proxy::PROXY_VERSION
            ));
            let (pw, ph) = cinecut_media::proxy::proxy_size((dw, dh));
            (p.is_file() && w <= pw && h <= ph).then_some(p)
        });
        let (file, look, look_key) = match (&proxy, &source, self.backend()) {
            (Some(p), _, _) => (p.clone(), decode::Look::default(), PROXY_FRAMES),
            (None, Some((_, picture)), Some(b)) => {
                let l = decode::Look::of(b, picture);
                let k = l.key();
                (file, l, k)
            }
            _ => (file, decode::Look::default(), 0),
        };
        let fingerprint = source.as_ref().map(|(fp, _)| fp);
        let mut frames: Vec<Option<Image>> = times
            .iter()
            .map(|t| fingerprint.and_then(|fp| self.cache().frame(fp, *t, w, h, look_key)))
            .collect();
        if let Some(files) = &per_pick {
            // One-frame renders: each file holds just its pick.
            let backend = self.backend().ok_or("media backend unavailable")?.clone();
            for (k, f) in files.iter().enumerate() {
                let img = decode::extract_source_frames(
                    &backend,
                    f,
                    &[Time::ZERO],
                    w,
                    h,
                    &decode::Look::default(),
                    cancel,
                )
                .into_iter()
                .next()
                .ok_or("no frame")?
                .map_err(|e| format!("frame at {}: {e}", picks[k].t.clock_short()))?;
                frames[k] = Some(img);
            }
        }
        if let Subject::Drawn { paint, neutral, .. } = subject {
            let ns: Vec<i64> = picks
                .iter()
                .map(|p| fps.time_to_frames_floor(p.t))
                .collect();
            for (k, img) in self
                .draw_drawn(paint, &ns, (w, h), *neutral)?
                .into_iter()
                .enumerate()
            {
                frames[k] = Some(img);
            }
        }
        if let Subject::Painted {
            id, frames: total, ..
        } = subject
        {
            let ns: Vec<i64> = picks
                .iter()
                .map(|p| fps.time_to_frames_floor(p.t))
                .collect();
            if let Some(n) = ns.iter().find(|&&n| n < 0 || n >= *total) {
                return Err(format!(
                    "{} is outside clip '{id}' (it lasts {})",
                    fps.frames_to_time(*n).clock_short(),
                    fps.frames_to_time(*total).clock_short()
                ));
            }
            let (images, proxy) = self.painted_frames(subject, &ns, (w, h), cancel)?;
            for (k, img) in images.into_iter().enumerate() {
                frames[k] = Some(img);
            }
            if proxy {
                notes.push("read from its proxy, as previews read it".into());
            }
        }
        let missing: Vec<usize> = (0..frames.len()).filter(|i| frames[*i].is_none()).collect();
        if !missing.is_empty() {
            let backend = self.backend().ok_or("media backend unavailable")?.clone();
            let want_times: Vec<Time> = missing.iter().map(|i| times[*i]).collect();
            let got =
                decode::extract_source_frames(&backend, &file, &want_times, w, h, &look, cancel);
            for (k, r) in missing.iter().zip(got) {
                match r {
                    Ok(img) => {
                        if let Some(fp) = fingerprint {
                            self.cache().put_frame(fp, times[*k], look_key, &img);
                        }
                        frames[*k] = Some(img);
                    }
                    Err(e) => return Err(format!("frame at {}: {e}", times[*k].clock_short())),
                }
            }
        }
        let mut lines = vec![title.clone()];
        lines.extend(notes);
        let mut meta = Vec::new();
        let mut images = Vec::new();
        let mut tiles: Vec<Tile> = Vec::new();
        for (i, (p, img)) in picks.iter().zip(frames).enumerate() {
            let Some(img) = img else { continue };
            let label = format!("#{} {}", i + 1, p.label);
            lines.push(format!(
                "{label}{}",
                p.sub
                    .as_ref()
                    .map(|s| format!(" | {s}"))
                    .unwrap_or_default()
            ));
            let mut m = p.meta.clone();
            merge(&mut m, json!({ "i": i + 1 }));
            meta.push(m);
            if single {
                let mut big = img;
                let caption = format!(
                    "{label}{}",
                    p.sub.as_ref().map(|s| format!(" {s}")).unwrap_or_default()
                );
                big.label(6, 6, &caption, 2, ACCENT, [0, 0, 0]);
                images.push(encode_image(&big, fmt)?);
            } else {
                tiles.push(Tile {
                    image: img,
                    label,
                    sub: p.sub.clone(),
                    accent: None,
                });
            }
        }
        if !single {
            let cols = auto_cols(tiles.len(), w, h, SHEET_MAX_W);
            let sheet = contact_sheet(&title, &tiles, cols);
            images.push(encode_image(&sheet, fmt)?);
        }
        if let Some(note) = analysis_note {
            lines.push(note);
        }
        lines.extend(heavy_hint);
        let data = json!({ "target": req.target, "mode": mode, "frames": meta });
        Ok(Reply {
            ok: true,
            text: lines.join("\n"),
            images,
            data,
        })
    }

    /// Clip frames `ns` of a drawing at `size`, drawn as renders draw them (through the
    /// planes of a render, with alpha), on neutral grey where they are transparent. `neutral`:
    /// the neutral picture is the clip's own.
    fn draw_drawn(
        &mut self,
        paint: &Paint,
        ns: &[i64],
        (w, h): (u32, u32),
        neutral: bool,
    ) -> Result<Vec<Image>, String> {
        let own = neutral.then(|| neutral_picture(w, h));
        let picture = own.as_deref().map(|yuv| Picture {
            w,
            h,
            yuv,
            alpha: true,
            inside: Rect { x: 0, y: 0, w, h },
        });
        self.draw_frames(paint, ns, (w, h), true, &vec![picture; ns.len()])
    }

    /// Clip frames `ns` of the clip of footage with effects `subject` at `size`: its own picture
    /// as a render hands it to its effects (`pictures`, from a plan of the clip alone), drawn by
    /// them. Frames are decoded in one run per group of nearby frames, or in one run from the
    /// clip's in point when its footage cannot be seeked to a frame; from a proxy when the frames
    /// fit into it (then the second value is true).
    fn painted_frames(
        &mut self,
        subject: &Subject,
        ns: &[i64],
        (w, h): (u32, u32),
        cancel: &CancelToken,
    ) -> Result<(Vec<Image>, bool), String> {
        let Subject::Painted {
            id,
            asset,
            overlay,
            display,
            crop,
            ..
        } = subject
        else {
            return Err("not a clip with effects".into());
        };
        let backend = self.backend().ok_or("media backend unavailable")?.clone();
        let project = std::sync::Arc::clone(self.session_project());
        let fps = project.settings.fps;
        let seekable = (project.clips.get(id))
            .and_then(|c| paint_of(&project, c))
            .and_then(|p| p.inputs.first().map(|i| i.seekable))
            .unwrap_or(false);
        let proxy = (project.assets.get(asset)).is_some_and(|a| self.proxy_of(a).is_some())
            && proxy_fits(*display, *crop, (w, h));
        let gap = fps.time_to_frames_round(Time::from_secs(PICTURE_GAP_SECONDS));
        let mut out: Vec<Option<Image>> = (0..ns.len()).map(|_| None).collect();
        for (lo, hi) in frame_ranges(ns, seekable, gap) {
            let at: Vec<usize> = (0..ns.len())
                .filter(|&k| ns[k] >= lo && ns[k] < hi)
                .collect();
            let want: Vec<i64> = at.iter().map(|&k| ns[k]).collect();
            let mut plan = clip_alone(&project, id, *overlay, (lo, hi)).map_err(|d| {
                (d.iter().map(|d| d.message.as_str()))
                    .collect::<Vec<_>>()
                    .join("; ")
            })?;
            if proxy {
                self.use_proxies(&project, &mut plan);
            }
            let pictures =
                cinecut_media::pictures::pictures(&backend, &plan, (w, h), &want, cancel)
                    .map_err(|e| e.to_string())?;
            let paint = (plan.paints().next().cloned()).ok_or("the clip has no effects")?;
            let under: Vec<Option<Picture>> = (pictures.frames.iter())
                .map(|yuv| {
                    Some(Picture {
                        w,
                        h,
                        yuv,
                        alpha: pictures.alpha,
                        inside: pictures.inside,
                    })
                })
                .collect();
            let images = self.draw_frames(&paint, &want, (w, h), pictures.alpha, &under)?;
            for (k, img) in at.into_iter().zip(images) {
                out[k] = Some(img);
            }
        }
        let images = (out.into_iter())
            .map(|i| i.ok_or("a frame was not drawn"))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((images, proxy))
    }

    /// Frames `ns` of `paint` at `size` through the renders' painter, each over its picture in
    /// `under` (planes with alpha when `alpha`), on neutral grey where they are transparent.
    fn draw_frames(
        &mut self,
        paint: &Paint,
        ns: &[i64],
        (w, h): (u32, u32),
        alpha: bool,
        under: &[Option<Picture>],
    ) -> Result<Vec<Image>, String> {
        let prepared = self.shelf.prepare(&self.fs, &self.base_dir, [paint])?;
        let painters = crate::fx::FxPainters::new(prepared);
        let painter = painters.painter(paint, (w, h), alpha)?;
        let mut planes = vec![0u8; frame_len((w, h), alpha)];
        let mut canvas = cinecut_effects::Canvas::new(w, h);
        let mut out = Vec::with_capacity(ns.len());
        for (k, &n) in ns.iter().enumerate() {
            painter
                .paint(n, under.get(k).copied().flatten(), &mut planes)
                .map_err(|e| format!("frame {n}: {e}"))?;
            let p = cinecut_effects::Planes {
                w,
                h,
                data: &planes,
                alpha,
            };
            cinecut_effects::yuv::to_rgba(&p, cinecut_effects::Rect::full(w, h), &mut canvas)?;
            // Premultiplied: what is left of the backdrop shows through.
            let rgb: Vec<u8> = canvas
                .px
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|c| {
                    let rest = u16::from(255 - c[3]) * u16::from(BACKDROP);
                    let back = ((rest + 127) / 255) as u8;
                    [
                        c[0].saturating_add(back),
                        c[1].saturating_add(back),
                        c[2].saturating_add(back),
                    ]
                })
                .collect();
            out.push(Image::from_rgb(w, h, rgb).ok_or("a drawn frame of the wrong size")?);
        }
        Ok(out)
    }

    fn watch_audio(
        &mut self,
        req: &WatchReq,
        subject: &Subject,
        from: Time,
        to: Time,
        fmt: Format,
        cancel: &CancelToken,
    ) -> Result<Reply, String> {
        let (analysis, origin, title, note) = match subject {
            Subject::Drawn { id, label, .. } => {
                return Err(format!("'{label}' is {} and has no sound", drawn_kind(id)));
            }
            Subject::Painted { id, .. } => {
                return Err(format!("'{id}' is heard as its source"));
            }
            Subject::Source {
                id,
                label,
                fingerprint,
                origin,
                ..
            } => {
                let mut note = None;
                if self.cache().audio(fingerprint).is_none() {
                    let has_audio = self.project().assets[id].media.audio.is_some();
                    if !has_audio {
                        return Err(format!("'{id}' has no audio stream"));
                    }
                    note = Some(self.analyze(id, cancel)?);
                }
                let a = self
                    .cache()
                    .audio(fingerprint)
                    .ok_or("audio analysis unavailable")?;
                (a, *origin, format!("{label} audio"), note)
            }
            Subject::Timeline => {
                // The mix of the requested range only.
                let total = self.project().total_frames();
                let fps = self.project().settings.fps;
                let a = fps.time_to_frames_floor(from).clamp(0, (total - 1).max(0));
                let b = (fps.time_to_frames_floor(to) + 1).clamp(a + 1, total.max(a + 1));
                let range = (a > 0 || b < total).then_some((a, b));
                let shift = fps.frames_to_time(range.map_or(0, |r| r.0));
                let len = fps.frames_to_time(range.map_or(total, |r| r.1 - r.0));
                let (path, rendered) = self.ensure_preview(range, cancel)?;
                let fp = cinecut_media::probe::fingerprint(&path).map_err(|e| e.to_string())?;
                let a = match self.cache().audio(&fp) {
                    Some(a) => a,
                    None => {
                        let backend = self.backend().ok_or("media backend unavailable")?.clone();
                        let p = self.project();
                        let a = decode::analyze_audio(
                            &backend,
                            &path,
                            p.settings.sample_rate,
                            2,
                            len,
                            cancel,
                        )
                        .map_err(|e| e.to_string())?;
                        self.cache().put_audio(&fp, &a)?;
                        a
                    }
                };
                (
                    a,
                    Time(-shift.0),
                    format!("timeline rev {} audio (rendered mix)", self.rev()),
                    rendered.then(|| "rendered a preview of the current revision".to_string()),
                )
            }
        };
        let a0 = origin.saturating_add(from);
        let a1 = origin.saturating_add(to);
        // Times are shown on the subject's clock: a range render of the timeline starts at
        // `-origin`.
        let timeline = matches!(subject, Subject::Timeline);
        let shown = |t: Time| {
            if timeline {
                t.saturating_sub(origin)
            } else {
                t
            }
        };
        let width = req.size.unwrap_or(1200).clamp(320, 1600);
        let img = cinecut_perception::audio::waveform(
            &analysis,
            a0,
            a1,
            width,
            260,
            &format!(
                "{title} {}-{}",
                shown(a0).clock_short(),
                shown(a1).clock_short()
            ),
        );
        let (peak, rms, clipped) = analysis.range_levels(a0, a1);
        let silences = analysis.silence_in(a0, a1);
        let mut t = format!(
            "{title} {}-{}: peak {peak:.1} dBFS, mean rms {rms:.1} dBFS, file loudness {}{}",
            shown(a0).clock_short(),
            shown(a1).clock_short(),
            analysis
                .lufs
                .map(|l| format!("{l:.1} LUFS"))
                .unwrap_or_else(|| "n/a".into()),
            if clipped > 0 {
                format!(", {clipped} clipped windows")
            } else {
                String::new()
            }
        );
        if silences.is_empty() {
            t.push_str("\nsilence (< -45 dBFS, >= 0.4s): none");
        } else {
            let list: Vec<String> = silences
                .iter()
                .take(20)
                .map(|(s, e)| format!("{}-{}", shown(*s).clock_short(), shown(*e).clock_short()))
                .collect();
            t.push_str(&format!(
                "\nsilence (< -45 dBFS, >= 0.4s): {}{}",
                list.join(" "),
                if silences.len() > 20 { " …" } else { "" }
            ));
        }
        let asset = match subject {
            Subject::Source { id, .. } | Subject::Painted { asset: id, .. } => Some(id.as_str()),
            Subject::Drawn { .. } | Subject::Timeline => None,
        };
        t.push('\n');
        t.push_str(&self.watch_transcript(asset, shown(a0), shown(a1)));
        if let Some(n) = note {
            t.push_str(&format!("\n{n}"));
        }
        let data = json!({
            "target": req.target, "mode": "audio", "peak_db": peak, "rms_db": rms, "lufs": analysis.lufs, "clipped_windows": clipped,
            "silence": silences.iter().map(|(s, e)| json!([shown(*s).as_secs_f64(), shown(*e).as_secs_f64()])).collect::<Vec<_>>()
        });
        let img = encode_image(&img, fmt)?;
        Ok(Reply {
            ok: true,
            text: t,
            images: vec![img],
            data,
        })
    }

    pub(crate) fn session_project(&self) -> &std::sync::Arc<Project> {
        self.session.project()
    }
}

fn merge(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, v) in s {
                d.insert(k, v);
            }
        }
        (d, s) if !s.is_null() => *d = s,
        _ => {}
    }
}

fn encode_image(img: &Image, fmt: Format) -> Result<ImageOut, String> {
    let data = encode::encode(img, fmt, 82)?;
    Ok(ImageOut {
        mime: fmt.mime(),
        data,
        width: img.w,
        height: img.h,
    })
}

/// The neutral picture of `w` x `h`, yuva420p: two greys in squares, opaque.
fn neutral_picture(w: u32, h: u32) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let side = (hu / 9).max(1);
    let mut data = Vec::with_capacity(cinecut_effects::yuv::frame_len(w, h, true));
    for y in 0..hu {
        data.extend((0..wu).map(|x| NEUTRAL[(x / side + y / side) % 2]));
    }
    let chroma = wu.div_ceil(2) * hu.div_ceil(2);
    data.resize(data.len() + 2 * chroma, 128);
    data.resize(data.len() + wu * hu, 255);
    data
}

/// Whether clip `id` is shown as an overlay (on V2..V9), and whose rules it is shown by.
fn placement(p: &Project, id: &str) -> (bool, String) {
    let has = |items: &[Item]| {
        items
            .iter()
            .any(|i| matches!(i, Item::Clip { clip } | Item::Placed { clip, .. } if clip == id))
    };
    if let Some(t) =
        (p.timeline.tracks.iter()).find(|t| overlay_track_number(&t.id).is_some() && has(&t.items))
    {
        return (true, t.id.clone());
    }
    if has(&p.main_track().items) {
        return (false, "V1".into());
    }
    match p.sequences.iter().find(|(_, items)| has(items)) {
        Some((name, _)) => (false, format!("V1, in sequence {name}")),
        None => (false, "V1, not placed".into()),
    }
}

/// Ranges of clip frames `[lo, hi)` to decode for `ns`: one for all when the footage cannot be
/// seeked to a frame (it is decoded from the clip's in point anyway), else one per run of frames
/// at most `gap` apart.
fn frame_ranges(ns: &[i64], seekable: bool, gap: i64) -> Vec<(i64, i64)> {
    let mut sorted = ns.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for n in sorted {
        match out.last_mut() {
            Some(r) if !seekable || n - (r.1 - 1) <= gap => r.1 = n + 1,
            _ => out.push((n, n + 1)),
        }
    }
    out
}

/// Whether a proxy of a source of display size `src` holds the pixels a picture of `size` shows
/// of it, cropped by `crop` (fractions of the left, top, right and bottom) and fitted.
fn proxy_fits(src: (u32, u32), crop: [f64; 4], (w, h): (u32, u32)) -> bool {
    let (pw, ph) = cinecut_media::proxy::proxy_size(src);
    let cw = f64::from(src.0) * (1.0 - crop[0] - crop[2]);
    let ch = f64::from(src.1) * (1.0 - crop[1] - crop[3]);
    if cw <= 0.0 || ch <= 0.0 {
        return false;
    }
    let s = (f64::from(w) / cw).min(f64::from(h) / ch);
    s * f64::from(src.0) <= f64::from(pw) + 0.5 && s * f64::from(src.1) <= f64::from(ph) + 0.5
}

/// What a drawn subject is, for messages: a drawing, or the definition of an effect.
fn drawn_kind(id: &str) -> &'static str {
    if id.starts_with("effect:") {
        "an effect"
    } else {
        "a drawing"
    }
}

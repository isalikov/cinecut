//! Structural validation and analysis-free craftsmanship lint.
//!
//! Errors are hard structural problems: strict evaluation rejects any state that has one.
//! Warnings are likely technical problems. Infos are notable facts that may be intentional.
//! Every diagnostic names the affected object and, when it has one, its timeline range.

use crate::project::{Item, PlacedKind, Project};
use crate::time::Time;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
    Info,
}

impl Severity {
    pub fn tag(self) -> &'static str {
        match self {
            Severity::Error => "ERROR",
            Severity::Warn => "WARN",
            Severity::Info => "INFO",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    /// Affected object id (clip, asset, track, setting).
    pub object: String,
    /// Timeline range `[start, end)` when the problem has one.
    pub range: Option<(Time, Time)>,
    pub message: String,
}

impl Diagnostic {
    pub fn new(
        severity: Severity,
        code: &str,
        object: impl Into<String>,
        message: impl Into<String>,
    ) -> Diagnostic {
        Diagnostic {
            severity,
            code: code.into(),
            object: object.into(),
            range: None,
            message: message.into(),
        }
    }

    pub fn at(mut self, start: Time, end: Time) -> Diagnostic {
        self.range = Some((start, end));
        self
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.severity.tag(), self.code, self.object)?;
        if let Some((a, b)) = self.range {
            write!(f, " [{}..{}]", a.clock_short(), b.clock_short())?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Hard limits that keep evaluation and rendering bounded.
pub const MAX_TIMELINE_ITEMS: usize = 2_000;
pub const MAX_ASSETS: usize = 500;

/// Structural errors plus analysis-free warnings and infos, with the lint policy applied.
pub fn validate(p: &Project) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let s = &p.settings;
    let fps = s.fps;

    if s.width < 16
        || s.height < 16
        || s.width > 8192
        || s.height > 8192
        || !s.width.is_multiple_of(2)
        || !s.height.is_multiple_of(2)
    {
        out.push(Diagnostic::new(
            Severity::Error,
            "BAD_SIZE",
            "settings",
            format!(
                "frame size {}x{} must be even and within 16..8192",
                s.width, s.height
            ),
        ));
    }
    if fps.as_f64() < 1.0 || fps.as_f64() > 240.0 {
        out.push(Diagnostic::new(
            Severity::Error,
            "BAD_FPS",
            "settings",
            format!("fps {fps} must be within 1..240"),
        ));
    }
    if !(8_000..=192_000).contains(&s.sample_rate) {
        out.push(Diagnostic::new(
            Severity::Error,
            "BAD_SAMPLE_RATE",
            "settings",
            format!("sample rate {} must be within 8000..192000", s.sample_rate),
        ));
    }
    if p.assets.len() > MAX_ASSETS {
        out.push(Diagnostic::new(
            Severity::Error,
            "TOO_MANY_ASSETS",
            "project",
            format!("{} assets exceed the limit of {MAX_ASSETS}", p.assets.len()),
        ));
    }

    for track in &p.timeline.tracks {
        if track.items.len() > MAX_TIMELINE_ITEMS {
            out.push(Diagnostic::new(
                Severity::Error,
                "TOO_MANY_ITEMS",
                track.id.clone(),
                format!(
                    "{} items exceed the limit of {MAX_TIMELINE_ITEMS}",
                    track.items.len()
                ),
            ));
        }
        for item in &track.items {
            match item {
                Item::Clip { clip } if !p.clips.contains_key(clip) => {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "UNKNOWN_CLIP",
                        clip.clone(),
                        format!("track {} references a clip that does not exist", track.id),
                    ));
                }
                Item::Gap { duration }
                    if duration.0 <= 0 || fps.time_to_frames_round(*duration) < 1 =>
                {
                    out.push(Diagnostic::new(
                        Severity::Error,
                        "BAD_GAP",
                        track.id.clone(),
                        format!("gap of {duration} is shorter than one frame"),
                    ));
                }
                _ => {}
            }
        }
    }

    let on_timeline: BTreeSet<&str> = p
        .main_track()
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Clip { clip } => Some(clip.as_str()),
            Item::Gap { .. } => None,
        })
        .collect();

    for c in p.clips.values() {
        let Some(a) = p.assets.get(&c.asset) else {
            out.push(Diagnostic::new(
                Severity::Error,
                "MISSING_ASSET",
                c.id.clone(),
                format!("asset '{}' is not in the project", c.asset),
            ));
            continue;
        };
        if c.src_in.is_negative() {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_RANGE",
                c.id.clone(),
                format!("source in {} is before the start of '{}'", c.src_in, a.id),
            ));
        }
        if c.src_out <= c.src_in {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_RANGE",
                c.id.clone(),
                format!(
                    "source out {} is not after source in {}",
                    c.src_out, c.src_in
                ),
            ));
            continue;
        }
        let frames = c.frames(fps);
        if frames < 1 {
            out.push(Diagnostic::new(
                Severity::Error,
                "TOO_SHORT",
                c.id.clone(),
                format!("{} is shorter than one timeline frame", c.src_len()),
            ));
            continue;
        }
        let eff_out = c.src_in.saturating_add(fps.frames_to_time(frames));
        let avail = a.video_duration();
        // Allow half a timeline frame of quantization slack past the end of the source
        // (renderers hold the last frame to fill it).
        let slack = Time(fps.frame_duration().0 / 2);
        if eff_out > avail.saturating_add(slack) {
            out.push(Diagnostic::new(
                Severity::Error,
                "OUT_OF_RANGE",
                c.id.clone(),
                format!(
                    "source range {}..{} exceeds '{}' duration {}",
                    c.src_in, eff_out, a.id, avail
                ),
            ));
        }
        if a.media.video.is_none() && on_timeline.contains(c.id.as_str()) {
            out.push(Diagnostic::new(
                Severity::Error,
                "NO_VIDEO",
                c.id.clone(),
                format!("asset '{}' has no video stream; V1 needs video", a.id),
            ));
        }
        let clip_len = fps.frames_to_time(frames);
        if c.fade_in.is_negative()
            || c.fade_out.is_negative()
            || c.fade_in.saturating_add(c.fade_out) > clip_len
        {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_FADE",
                c.id.clone(),
                format!(
                    "fades {}+{} exceed clip length {}",
                    c.fade_in, c.fade_out, clip_len
                ),
            ));
        }
        if !c.gain_db.is_finite() || c.gain_db > 40.0 || c.gain_db < -100.0 {
            out.push(Diagnostic::new(
                Severity::Error,
                "BAD_GAIN",
                c.id.clone(),
                format!("gain {} dB must be within -100..40", c.gain_db),
            ));
        }
    }

    // Analysis-free lint over the placed timeline.
    let layout = p.layout();
    if layout.is_empty() {
        out.push(Diagnostic::new(
            Severity::Info,
            "EMPTY_TIMELINE",
            "V1",
            "timeline has no items",
        ));
    }
    for placed in &layout {
        let start = fps.frames_to_time(placed.start);
        let end = fps.frames_to_time(placed.end());
        match &placed.kind {
            PlacedKind::Clip { clip, asset, .. } => {
                let len = end.saturating_sub(start);
                if placed.frames >= 1 && len < s.lint.min_clip {
                    out.push(
                        Diagnostic::new(
                            Severity::Warn,
                            "SHORT_CLIP",
                            clip.clone(),
                            format!("{len} is shorter than the {} minimum", s.lint.min_clip),
                        )
                        .at(start, end),
                    );
                }
                if let Some(a) = p.assets.get(asset) {
                    if a.media.audio.is_none() {
                        out.push(
                            Diagnostic::new(
                                Severity::Info,
                                "NO_AUDIO",
                                clip.clone(),
                                format!("'{}' has no audio; silence is used", a.id),
                            )
                            .at(start, end),
                        );
                    }
                    if let Some(v) = &a.media.video {
                        if v.rate != fps {
                            out.push(
                                Diagnostic::new(
                                    Severity::Info,
                                    "RATE_CONVERSION",
                                    clip.clone(),
                                    format!("source {} fps is resampled to {fps} fps", v.rate),
                                )
                                .at(start, end),
                            );
                        }
                        if v.vfr {
                            out.push(
                                Diagnostic::new(
                                    Severity::Info,
                                    "VFR_SOURCE",
                                    clip.clone(),
                                    format!(
                                        "'{}' has a variable frame rate; frames are resampled",
                                        a.id
                                    ),
                                )
                                .at(start, end),
                            );
                        }
                        let src_ar = v.display_width as u64 * s.height as u64;
                        let dst_ar = v.display_height as u64 * s.width as u64;
                        if src_ar.abs_diff(dst_ar) * 100 > dst_ar {
                            out.push(
                                Diagnostic::new(
                                    Severity::Info,
                                    "LETTERBOX",
                                    clip.clone(),
                                    format!(
                                        "{}x{} source is fitted into {}x{} with black bars",
                                        v.display_width, v.display_height, s.width, s.height
                                    ),
                                )
                                .at(start, end),
                            );
                        }
                    }
                }
            }
            PlacedKind::Gap => {
                out.push(
                    Diagnostic::new(
                        Severity::Info,
                        "GAP",
                        format!("item{}", placed.index),
                        "black and silence",
                    )
                    .at(start, end),
                );
            }
        }
    }

    apply_policy(p, &mut out);
    out
}

/// Drop suppressed warnings/infos (errors are never suppressed) and dedupe identical lines.
pub fn apply_policy(p: &Project, diags: &mut Vec<Diagnostic>) {
    let ignore: BTreeSet<&str> = p.settings.lint.ignore.iter().map(|s| s.as_str()).collect();
    diags.retain(|d| d.severity == Severity::Error || !ignore.contains(d.code.as_str()));
    diags.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then(a.range.map(|r| r.0).cmp(&b.range.map(|r| r.0)))
    });
    diags.dedup();
}

pub fn has_errors(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| d.severity == Severity::Error)
}

/// One-line lint summary used in observations: `clean`, `2 warn, 1 info`, `1 error`.
pub fn summary(diags: &[Diagnostic]) -> String {
    let e = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let w = diags
        .iter()
        .filter(|d| d.severity == Severity::Warn)
        .count();
    let i = diags
        .iter()
        .filter(|d| d.severity == Severity::Info)
        .count();
    if e + w == 0 {
        return if i == 0 {
            "clean".into()
        } else {
            format!("clean ({i} info)")
        };
    }
    let mut parts = Vec::new();
    if e > 0 {
        parts.push(format!("{e} error"));
    }
    if w > 0 {
        parts.push(format!("{w} warn"));
    }
    if i > 0 {
        parts.push(format!("{i} info"));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Asset, AudioInfo, Clip, MediaInfo, VideoInfo};
    use crate::time::Rate;

    fn asset(id: &str, secs: i64, audio: bool) -> Asset {
        Asset {
            id: id.into(),
            path: format!("/m/{id}.mp4"),
            fingerprint: "x".into(),
            media: MediaInfo {
                container: "mp4".into(),
                duration: Time::from_secs(secs),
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
                audio: audio.then(|| AudioInfo {
                    codec: "aac".into(),
                    sample_rate: 48000,
                    channels: 2,
                    layout: None,
                    duration: None,
                }),
                audio_streams: audio as u32,
            },
        }
    }

    fn project() -> Project {
        let mut p = Project::new("v");
        p.assets.insert("a".into(), asset("a", 10, true));
        p
    }

    fn codes(d: &[Diagnostic]) -> Vec<&str> {
        d.iter().map(|x| x.code.as_str()).collect()
    }

    #[test]
    fn clean_timeline() {
        let mut p = project();
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::from_secs(1), Time::from_secs(3)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        let d = validate(&p);
        assert!(d.is_empty(), "{d:?}");
        assert_eq!(summary(&d), "clean");
    }

    #[test]
    fn structural_errors() {
        let mut p = project();
        p.clips.insert(
            "rev".into(),
            Clip::new("rev", "a", Time::from_secs(3), Time::from_secs(1)),
        );
        p.clips.insert(
            "long".into(),
            Clip::new("long", "a", Time::from_secs(5), Time::from_secs(11)),
        );
        p.clips.insert(
            "ghost".into(),
            Clip::new("ghost", "zz", Time::ZERO, Time::from_secs(1)),
        );
        p.clips.insert(
            "tiny".into(),
            Clip::new("tiny", "a", Time::ZERO, Time::from_millis(10)),
        );
        let mut faded = Clip::new("faded", "a", Time::ZERO, Time::from_secs(1));
        faded.fade_in = Time::from_secs(1);
        faded.fade_out = Time::from_millis(100);
        p.clips.insert("faded".into(), faded);
        p.main_track_mut().items = vec![
            Item::Clip {
                clip: "nope".into(),
            },
            Item::Gap {
                duration: Time::ZERO,
            },
        ];
        let d = validate(&p);
        let c = codes(&d);
        for code in [
            "BAD_RANGE",
            "OUT_OF_RANGE",
            "MISSING_ASSET",
            "TOO_SHORT",
            "BAD_FADE",
            "UNKNOWN_CLIP",
            "BAD_GAP",
        ] {
            assert!(c.contains(&code), "missing {code} in {c:?}");
        }
        assert!(has_errors(&d));
    }

    #[test]
    fn rounding_slack_at_source_end() {
        let mut p = project();
        // 9.97..10.0 (0.9 frames) quantizes up to one frame ending at 10.0033 s: within the
        // half-frame slack, so it is accepted.
        p.clips.insert(
            "end".into(),
            Clip::new(
                "end",
                "a",
                Time::parse_secs("9.97").unwrap(),
                Time::from_secs(10),
            ),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "end".into() });
        assert!(!has_errors(&validate(&p)), "{:?}", validate(&p));
    }

    #[test]
    fn warnings_infos_and_policy() {
        let mut p = project();
        p.assets.insert("silent".into(), asset("silent", 10, false));
        p.clips.insert(
            "blink".into(),
            Clip::new("blink", "a", Time::ZERO, Time::from_millis(200)),
        );
        p.clips.insert(
            "quiet".into(),
            Clip::new("quiet", "silent", Time::ZERO, Time::from_secs(2)),
        );
        p.main_track_mut().items = vec![
            Item::Clip {
                clip: "blink".into(),
            },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip {
                clip: "quiet".into(),
            },
        ];
        let d = validate(&p);
        let c = codes(&d);
        assert!(
            c.contains(&"SHORT_CLIP") && c.contains(&"NO_AUDIO") && c.contains(&"GAP"),
            "{c:?}"
        );
        let short = d.iter().find(|x| x.code == "SHORT_CLIP").unwrap();
        assert_eq!(short.range, Some((Time::ZERO, Time::from_millis(200))));
        assert_eq!(summary(&d), "1 warn, 2 info");
        p.settings.lint.ignore = vec!["SHORT_CLIP".into(), "GAP".into()];
        assert_eq!(codes(&validate(&p)), vec!["NO_AUDIO"]);
    }

    #[test]
    fn letterbox_and_rate_conversion() {
        let mut p = project();
        p.settings.width = 1080;
        p.settings.height = 1920;
        p.settings.fps = Rate::fps(25);
        p.clips.insert(
            "c".into(),
            Clip::new("c", "a", Time::ZERO, Time::from_secs(2)),
        );
        p.main_track_mut()
            .items
            .push(Item::Clip { clip: "c".into() });
        let c = validate(&p);
        let codes = codes(&c);
        assert!(
            codes.contains(&"LETTERBOX") && codes.contains(&"RATE_CONVERSION"),
            "{codes:?}"
        );
    }
}

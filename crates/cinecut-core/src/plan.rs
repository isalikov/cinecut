//! Backend-independent render planning.
//!
//! A `RenderPlan` is a validated, fully resolved description of what to render: an ordered
//! list of segments with exact frame and sample counts. Sample counts are derived from
//! cumulative frame positions so audio and video stay in sync to within one sample. Backends
//! (FFmpeg today) compile a plan; they never interpret the project directly.

use crate::project::{PlacedKind, Project};
use crate::time::{Rate, Time};
use crate::validate::{self, Diagnostic};

#[derive(Debug, Clone, PartialEq)]
pub struct RenderPlan {
    pub width: u32,
    pub height: u32,
    pub fps: Rate,
    pub sample_rate: u32,
    /// Timeline frame where this plan starts (non-zero for range renders).
    pub start_frame: i64,
    pub total_frames: i64,
    pub total_samples: i64,
    pub segments: Vec<Segment>,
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
}

#[derive(Debug, Clone, PartialEq)]
pub enum SegmentSource {
    Media {
        asset: String,
        path: String,
        /// Source time of the segment's first frame.
        src_in: Time,
        has_audio: bool,
    },
    /// Black video and silence.
    Gap,
}

impl RenderPlan {
    pub fn duration(&self) -> Time {
        self.fps.frames_to_time(self.total_frames)
    }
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
    let mut segments = Vec::new();
    for placed in project.layout() {
        let a = placed.start.max(from);
        let b = placed.end().min(to);
        if b <= a {
            continue;
        }
        let head = a - placed.start; // frames trimmed from the segment start
        let frames = b - a;
        // Sample counts from cumulative positions relative to the render start.
        let samples = fps.frames_to_samples(b - from, s.sample_rate)
            - fps.frames_to_samples(a - from, s.sample_rate);
        let (source, clip, fade_in, fade_out, gain_db, mute) = match &placed.kind {
            PlacedKind::Clip {
                clip,
                asset,
                src_in,
                ..
            } => {
                let c = &project.clips[clip];
                let at = &project.assets[asset];
                let fi = fps.time_to_frames_round(c.fade_in);
                let fo = fps.time_to_frames_round(c.fade_out);
                // Fades keep their timeline position when a range cuts into the clip.
                let tail = placed.end() - b;
                (
                    SegmentSource::Media {
                        asset: asset.clone(),
                        path: at.path.clone(),
                        src_in: src_in.saturating_add(fps.frames_to_time(head)),
                        has_audio: at.media.audio.is_some(),
                    },
                    Some(clip.clone()),
                    (fi - head).max(0),
                    (fo - tail).max(0),
                    c.gain_db,
                    c.mute,
                )
            }
            PlacedKind::Gap => (SegmentSource::Gap, None, 0, 0, 0.0, false),
        };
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
        });
    }
    Ok(RenderPlan {
        width: s.width,
        height: s.height,
        fps,
        sample_rate: s.sample_rate,
        start_frame: from,
        total_frames: to - from,
        total_samples: fps.frames_to_samples(to - from, s.sample_rate),
        segments,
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

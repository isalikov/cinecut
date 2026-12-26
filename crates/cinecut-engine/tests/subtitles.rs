//! Subtitles against real FFmpeg: burned-in cues appear exactly on their frames, export as
//! SubRip/WebVTT (with ranges), long cues are flagged, and transcript cues follow the cut.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::decode::extract_frame;
use cinecut_media::{CancelToken, MediaError, Transcriber};
use cinecut_model::Rate;
use cinecut_model::project::TitlePos;
use cinecut_model::text::{TextStyle, Weight};
use cinecut_model::time::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript, Word};
use cinecut_perception::text::Font;
use serde_json::json;
use std::path::Path;

struct Mock;

impl Transcriber for Mock {
    fn model(&self) -> &str {
        "mock 1.0"
    }
    fn key(&self) -> &str {
        "mock1"
    }
    fn describe(&self) -> String {
        "mock 1.0".into()
    }
    fn transcribe(
        &self,
        _: &Path,
        regions: &[(Time, Time)],
        _: &CancelToken,
    ) -> Result<Transcript, MediaError> {
        let w = |a: &str, b: &str, t: &str| Word {
            start: Time::parse_secs(a).unwrap(),
            end: Time::parse_secs(b).unwrap(),
            text: t.into(),
            conf: None,
        };
        Ok(Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: "mock 1.0".into(),
            language: None,
            regions: regions.to_vec(),
            words: vec![
                w("0.2", "0.6", "One,"),
                w("0.8", "1.2", "two"),
                w("1.5", "2", "three."),
                w("2.5", "3", "Four"),
            ],
        })
    }
}

fn export(e: &mut Engine, kind: &str, out: &str, from: Option<&str>) -> String {
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: from.map(|f| json!(f)),
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

#[test]
fn burned_in_and_exported_subtitles() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("subtitles");
    std::fs::write(
        dir.join("subs.srt"),
        "1\n00:00:00,500 --> 00:00:01,000\nCUE\n\n2\n00:00:01,200 --> 00:00:01,700\nThis cue has far too many characters to read in time\n",
    )
    .unwrap();
    let c = CancelToken::new();
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let script = "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\ntimeline(red | trim(0, 2s))\nsubtitles(\"subs.srt\", size=0.15, bg=\"#00ff00\")";
    let r = e.eval(script, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("; subtitles: 2 cues"), "{}", r.text);
    assert!(
        r.text
            .contains("subtitles: 2 cues from file subs.srt (burned in, 15.0%)"),
        "{}",
        r.text
    );
    assert!(
        r.text
            .contains("WARN SUBTITLE_OVERFLOW cue2 [00:01.200..00:01.700]"),
        "{}",
        r.text
    );

    // Burned in: the first cue's green box is on frames 15..29 exactly.
    export(&mut e, "final", "subs.mp4", None);
    let out = dir.join("subs.mp4");
    let (_, bx, by, _, _) = cinecut_perception::text::title_layout(
        "CUE",
        TitlePos::Bottom,
        &TextStyle::new(0.15, [255; 4], Some([0, 255, 0, 255])),
        &Font::bundled(Weight::Bold),
        (320, 180),
    );
    let at = |k: i64| {
        let img = extract_frame(
            e.backend().unwrap(),
            &out,
            Rate::fps(30).frames_to_time(k),
            320,
            180,
            &c,
        )
        .unwrap();
        img.get((bx + 3) as u32, (by + 3) as u32)
    };
    let is = |px: [u8; 3], want: [u8; 3]| px.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 16);
    for (k, want) in [
        (14, [254, 0, 0]),
        (15, [0, 255, 0]),
        (29, [0, 255, 0]),
        (30, [254, 0, 0]),
    ] {
        assert!(is(at(k), want), "frame {k}: {:?} want {want:?}", at(k));
    }

    // Export as WebVTT and SubRip; a range shifts the cues to its start.
    assert!(export(&mut e, "subtitles", "out.vtt", None).contains("wrote 2 cues"));
    assert_eq!(
        std::fs::read_to_string(dir.join("out.vtt")).unwrap(),
        "WEBVTT\n\n00:00:00.500 --> 00:00:01.000\nCUE\n\n00:00:01.200 --> 00:00:01.700\nThis cue has far too many characters to read in time\n\n"
    );
    assert!(export(&mut e, "subtitles", "part.srt", Some("1s")).contains("wrote 1 cues"));
    assert!(
        std::fs::read_to_string(dir.join("part.srt"))
            .unwrap()
            .starts_with("1\n00:00:00,200 --> 00:00:00,700\n")
    );

    // From transcripts: cues follow the cut.
    e.set_transcriber(Some(Box::new(Mock)));
    let ti = e.inspect(
        &InspectReq {
            q: Some("transcript".into()),
            id: Some("red".into()),
            ..Default::default()
        },
        &c,
    );
    assert!(ti.ok, "{}", ti.text);
    let r = e.eval(
        "c = red | trim(0.5s, 2.5s)\ntimeline(c)\nsubtitles(from=\"timeline\", burn=false)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let cues = |e: &Engine| -> Vec<(i64, i64, String)> {
        e.project()
            .subtitles
            .as_ref()
            .unwrap()
            .cues
            .iter()
            .map(|q| (q.start.millis(), q.end.millis(), q.text.clone()))
            .collect()
    };
    assert_eq!(cues(&e), vec![(0, 1500, "One, two three.".to_string())]);
    let r = e.eval("c = red | trim(1s, 3s)", &EvalOpts::default(), &c);
    assert!(r.ok && r.text.contains("~subtitles"), "{}", r.text);
    assert_eq!(
        cues(&e),
        vec![
            (0, 1000, "two three.".to_string()),
            (1500, 2000, "Four".to_string())
        ]
    );
}

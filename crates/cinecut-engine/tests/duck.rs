//! Ducking against real FFmpeg: a bed with `duck=-12db` sits 12 dB lower while V1 is heard
//! and comes back in a pause, with ramps; a range render continues it; with a transcript the
//! bed ducks under the words only.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::{CancelToken, MediaError, Transcriber};
use cinecut_model::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript, Word};
use serde_json::json;
use std::path::Path;

/// A transcriber that hears one word, at 0.5..0.9 s of any file.
struct OneWord;

impl Transcriber for OneWord {
    fn model(&self) -> &str {
        "one-word 1"
    }
    fn key(&self) -> &str {
        "one-word-1"
    }
    fn describe(&self) -> String {
        "one-word 1".into()
    }
    fn transcribe(
        &self,
        _path: &Path,
        regions: &[(Time, Time)],
        _cancel: &CancelToken,
    ) -> Result<Transcript, MediaError> {
        Ok(Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: "one-word 1".into(),
            language: Some("en".into()),
            regions: regions.to_vec(),
            words: vec![Word {
                start: Time::from_millis(500),
                end: Time::from_millis(900),
                text: "hey".into(),
                conf: Some(0.9),
            }],
        })
    }
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) -> String {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

/// Level (dBFS) of the 660 Hz bed in `[from, from + dur)` s.
fn bed(file: &Path, from: f64, dur: f64) -> f64 {
    common::tone_db(&common::decode_audio(file, from, dur), 48_000, 660.0)
}

fn near(got: f64, want: f64, what: &str) {
    assert!(
        (got - want).abs() <= 0.8,
        "{what}: {got:.1} dB, want {want:.1}"
    );
}

#[test]
fn beds_duck_under_v1_and_come_back_in_pauses() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("duck");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    e.set_transcriber(None);
    let r = e.eval(
        r#"project(fps=30, size=(320,180))
red = load("red.mp4")
tone = load("tone660.m4a")
timeline(red | trim(0, 2s), gap(1s), red | trim(2s, 3s))
bed = music(tone | trim(0, 4s), volume=-12db, duck=-12db, duck_fade=0.2s)"#,
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("duck -12.0dB"), "{}", r.text);
    export(&mut e, "ducked.mp4", None);
    let out = dir.join("ducked.mp4");
    // The tone is at -18.1 dBFS: -30.1 at the bed's -12 dB, -42.1 ducked.
    near(bed(&out, 0.5, 1.0), -42.1, "under the first clip");
    near(bed(&out, 2.3, 0.4), -30.1, "in the pause");
    near(bed(&out, 3.3, 0.4), -42.1, "under the second clip");
    near(bed(&out, 2.05, 0.1), -36.1, "half way up the ramp");
    // A range starting in the pause continues the envelope.
    export(&mut e, "range.mp4", Some(("2.5s", "4s")));
    let range = dir.join("range.mp4");
    near(bed(&range, 0.0, 0.2), -30.1, "range: pause");
    near(bed(&range, 0.8, 0.4), -42.1, "range: second clip");

    // With a transcript, the bed ducks under the word (0.5..0.9 s of each clip's source).
    e.set_transcriber(Some(Box::new(OneWord)));
    let t = e.inspect(
        &InspectReq {
            q: Some("transcript".into()),
            id: Some("red".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(t.ok, "{}", t.text);
    export(&mut e, "words.mp4", None);
    let words = dir.join("words.mp4");
    near(bed(&words, 0.55, 0.3), -42.1, "under the word");
    near(bed(&words, 1.3, 0.5), -30.1, "after the word");
}

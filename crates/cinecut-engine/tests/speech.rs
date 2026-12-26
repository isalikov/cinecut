//! Using transcripts, with a mock `Transcriber` that returns fixed words (no speech model):
//! `phrase()`, `CUT_IN_SPEECH`, transcript lines in `watch mode=audio` (source and rendered
//! timeline, also where its clips are not transcribed), `inspect q=search`, and the
//! behaviour without a backend.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, InspectReq, WatchReq};
use cinecut_media::{CancelToken, MediaError, Transcriber};
use cinecut_model::time::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript, Word};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Mock(Arc<AtomicUsize>);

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
        path: &Path,
        regions: &[(Time, Time)],
        _cancel: &CancelToken,
    ) -> Result<Transcript, MediaError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let w = |a: &str, b: &str, t: &str| Word {
            start: Time::parse_secs(a).unwrap(),
            end: Time::parse_secs(b).unwrap(),
            text: t.into(),
            conf: Some(0.9),
        };
        let words = if path.ends_with("red.mp4") {
            vec![
                w("0.2", "0.6", "One,"),
                w("0.8", "1.2", "two"),
                w("1.5", "2", "three."),
                w("2.5", "3", "Four"),
            ]
        } else {
            vec![w("0.5", "1", "Blue"), w("1.2", "1.8", "sky.")]
        };
        Ok(Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: "mock 1.0".into(),
            language: Some("en".into()),
            regions: regions.to_vec(),
            words,
        })
    }
}

fn inspect(e: &mut Engine, q: &str, id: Option<&str>, text: Option<&str>) -> cinecut_engine::Reply {
    e.inspect(
        &InspectReq {
            q: Some(q.into()),
            id: id.map(String::from),
            text: text.map(String::from),
            ..Default::default()
        },
        &CancelToken::new(),
    )
}

fn watch_audio(e: &mut Engine, target: &str) -> String {
    watch_audio_in(e, target, None)
}

fn watch_audio_in(e: &mut Engine, target: &str, range: Option<(&str, &str)>) -> String {
    let r = e.watch(
        &WatchReq {
            target: target.into(),
            mode: Some("audio".into()),
            from: range.map(|r| r.0.into()),
            to: range.map(|r| r.1.into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

#[test]
fn transcripts_drive_phrase_lint_watch_and_search() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("speech");
    let c = CancelToken::new();
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    e.set_transcriber(Some(Box::new(Mock(Arc::clone(&calls)))));
    let script =
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")";
    assert!(e.eval(script, &EvalOpts::default(), &c).ok);

    // Not transcribed yet: phrase() refuses, watch says so.
    let r = e.eval("x = red | phrase(\"two\")", &EvalOpts::default(), &c);
    assert!(
        !r.ok && r.text.contains("'red' has no transcript yet"),
        "{}",
        r.text
    );
    assert!(
        watch_audio(&mut e, "blue")
            .contains("transcript: not transcribed yet (inspect q=transcript id=blue)")
    );
    // The rendered timeline claims no words where nothing of the range was transcribed, and
    // names only the clips of the range: red has no words after 3 s, blue starts at 4 s.
    assert!(e.eval("timeline(red, blue)", &EvalOpts::default(), &c).ok);
    let t = watch_audio(&mut e, "timeline");
    assert!(
        t.contains(
            "transcript of V1: not transcribed: red, blue, so its words are unknown \
             (inspect q=transcript id=red)"
        ),
        "{t}"
    );
    assert!(inspect(&mut e, "transcript", Some("red"), None).ok);
    let t = watch_audio_in(&mut e, "timeline", Some(("3.2s", "4.5s")));
    assert!(
        t.contains(
            "transcript of V1 (mock 1.0; not transcribed: blue): \
             no words in the transcribed clips of this range"
        ),
        "{t}"
    );
    let t = watch_audio_in(&mut e, "timeline", Some(("0s", "3s")));
    assert!(
        t.contains("transcript of V1 (mock 1.0):\n  00:00.200-00:02.000 One, two three."),
        "{t}"
    );
    assert!(inspect(&mut e, "transcript", Some("blue"), None).ok);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // phrase() picks the spoken words; a trim ending inside "sky" is flagged.
    let r = e.eval(
        "c = red | phrase(\"two three\")\nb = blue | trim(0, 1.5s)\ntimeline(c, b)",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let clip = &e.project().clips["c"];
    assert_eq!(
        (clip.src_in, clip.src_out),
        (Time::parse_secs("0.8").unwrap(), Time::from_secs(2))
    );
    assert!(
        r.text.contains("WARN CUT_IN_SPEECH b [00:02.400..00:02.700]: ends inside the spoken word \"sky.\" (00:01.200-00:01.800 in blue)"),
        "{}",
        r.text
    );
    assert!(
        !r.text.contains("CUT_IN_SPEECH c"),
        "cuts at word boundaries are fine"
    );

    // watch audio: source time for an asset, timeline time for the rendered timeline.
    let t = watch_audio(&mut e, "red");
    assert!(
        t.contains("transcript (mock 1.0):\n  00:00.200-00:02.000 One, two three.\n  00:02.500-00:03.000 Four"),
        "{t}"
    );
    let t = watch_audio(&mut e, "timeline");
    assert!(
        t.contains("transcript of V1 (mock 1.0):\n  00:00.000-00:01.200 two three.\n  00:01.700-00:02.700 Blue sky."),
        "{t}"
    );

    // search: speech in every transcribed asset (with where V1 plays it) and annotations.
    assert!(
        e.eval(
            "n1 = annotate(red, 0s, 1s, \"red card, blue sky behind\")",
            &EvalOpts::default(),
            &c
        )
        .ok
    );
    let r = inspect(&mut e, "search", None, Some("Blue sky"));
    assert!(r.ok, "{}", r.text);
    assert!(r.text.starts_with("\"Blue sky\": 2"), "{}", r.text);
    assert!(
        r.text
            .contains("speech blue 00:00.500-00:01.800 \"Blue sky.\" on V1: b@00:01.700"),
        "{}",
        r.text
    );
    assert!(
        r.text
            .contains("note n1 red 00:00.000-00:01.000 \"red card, blue sky behind\""),
        "{}",
        r.text
    );
    assert_eq!(r.data["hits"].as_array().unwrap().len(), 2);

    // A muted clip is not checked for cuts in speech.
    let r = e.eval("b = b | mute", &EvalOpts::default(), &c);
    assert!(r.ok && !r.text.contains("CUT_IN_SPEECH"), "{}", r.text);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "transcripts come from the cache"
    );

    // Without a backend: nothing is claimed.
    e.set_transcriber(None);
    assert!(watch_audio(&mut e, "red").contains("transcript: no transcription backend"));
    let r = inspect(&mut e, "search", None, Some("sky"));
    assert!(
        r.text
            .contains("not searched (no transcript and no transcription backend): blue, red"),
        "{}",
        r.text
    );
    let r = e.eval("y = red | phrase(\"two\")", &EvalOpts::default(), &c);
    assert!(!r.ok && r.text.contains("no transcript yet"), "{}", r.text);
}

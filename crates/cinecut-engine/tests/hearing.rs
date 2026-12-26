//! Checked speech with a mock `Transcriber` whose passes disagree on purpose: the reply of
//! `inspect q=transcript verify=true`, its cache and errors, and the lint that compares
//! subtitles with the checks (trims, speed, several clips per cue, drift).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, InspectReq, Reply};
use cinecut_media::{CancelToken, MediaError, Transcriber};
use cinecut_model::hearing::Pass;
use cinecut_model::time::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript, Word};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn s(x: f64) -> Time {
    Time::from_millis((x * 1000.0).round() as i64)
}

/// What is said in a file: words of 0.4 s from the given second. `a|b`: the passes take turns;
/// `_`: nothing; `~`: an invention, dropped. `a>b`: every second pass has `b` when the range is
/// longer than 3.2 s; `a<b`: when the range starts less than 0.3 s before the word.
const SAID: &[(&str, f64, &str)] = &[
    ("talk", 10.0, "А двигать|бегать начинаешь вроде неплохо"),
    ("talk", 14.0, "ещё что-то пошло"),
    ("talk", 20.0, "мы|_|_|_|_|_ идём|_|_|_|_|_"),
    ("talk", 30.0, "раз|раз|раз|раз|раз|два ну три"),
    ("talk", 34.0, "всё то|_|_|_|_|_ тут"),
    ("other", 12.0, "там бегать<бежать дальше"),
    ("other", 17.0, "~ ~"),
    ("other", 23.0, "тонко|_ слышно|_"),
    ("other", 28.0, "мы будем бегать>бежать завтра утром"),
    ("other", 32.0, "мы идём вместе домой потом"),
    ("other", 36.0, "мы мы пошли туда"),
    ("other", 5.0, "другой файл"),
];

/// Words of one pass over a range with `pad` seconds of context, and how many were dropped.
fn said(file: &str, range: (f64, f64), pad: f64, pass: usize) -> (Vec<Word>, usize) {
    let (from, to) = (range.0 - pad, range.1 + pad);
    let mut dropped = 0;
    // Word times differ a little between passes.
    let jitter = pass as f64 * 0.03 - 0.075;
    let mut out = Vec::new();
    for (_, at, text) in SAID.iter().filter(|x| x.0 == file) {
        for (i, w) in text.split(' ').enumerate() {
            let readings: Vec<&str> = w.split('|').collect();
            let mut word = readings[pass % readings.len()];
            let start = at + 0.4 * i as f64;
            for (sign, wrong) in [('>', range.1 - range.0 > 3.2), ('<', start - range.0 < 0.3)] {
                if let Some((a, b)) = word.split_once(sign) {
                    word = if wrong && pass % 2 == 1 { b } else { a };
                }
            }
            let (a, b) = (
                at + 0.4 * i as f64 + jitter,
                at + 0.4 * i as f64 + 0.4 + jitter,
            );
            if word == "~" {
                // Like the real backend: only inventions inside the range count.
                dropped += usize::from((a + b) / 2.0 >= range.0 && (a + b) / 2.0 < range.1);
            } else if word != "_" && a >= from && b <= to {
                out.push(Word {
                    start: s(a),
                    end: s(b),
                    text: word.into(),
                    conf: None,
                });
            }
        }
    }
    (out, dropped)
}

/// `hear` answers from `SAID`; `transcribe` gives the first pass over the whole file.
struct Mock {
    checks: Arc<AtomicUsize>,
    transcripts: Arc<AtomicUsize>,
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap().to_string_lossy().into_owned()
}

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
        _: &CancelToken,
    ) -> Result<Transcript, MediaError> {
        self.transcripts.fetch_add(1, Ordering::SeqCst);
        Ok(Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: "mock 1.0".into(),
            language: Some("ru".into()),
            regions: regions.to_vec(),
            words: said(&stem(path), (0.0, 0.0), 1e6, 0).0,
        })
    }
    fn hear(
        &self,
        path: &Path,
        from: Time,
        to: Time,
        _: Time,
        cancel: &CancelToken,
    ) -> Result<Vec<Pass>, MediaError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        Ok((0..6)
            .map(|i| {
                let pad = if i < 3 { 0.3 } else { 2.5 };
                let range = (from.as_secs_f64(), to.as_secs_f64());
                let (words, dropped) = said(&stem(path), range, pad, i);
                Pass {
                    dropped,
                    name: format!("p{i} +{pad}s"),
                    words,
                }
            })
            .collect())
    }
}

struct Lab {
    e: Engine,
    dir: PathBuf,
    checks: Arc<AtomicUsize>,
    transcripts: Arc<AtomicUsize>,
}

impl Lab {
    /// `talk` and `other`: 40 s of picture and sound; `mute_file` has no sound.
    fn new(tag: &str) -> Option<Lab> {
        if !common::ffmpeg_available() {
            return None;
        }
        let dir = common::workdir(tag);
        for (name, hz) in [("talk", "300"), ("other", "500")] {
            let st = Command::new("ffmpeg")
                .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
                .arg("color=s=64x36:r=30:d=40")
                .args(["-f", "lavfi", "-i"])
                .arg(format!("sine=f={hz}:sample_rate=48000:d=40"))
                .args(["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac"])
                .arg(dir.join(format!("{name}.mp4")))
                .status()
                .unwrap();
            assert!(st.success());
        }
        let mut e = Engine::new(Config {
            fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
            cache_dir: dir.join(".cache"),
            project: None,
            base_dir: dir.clone(),
        })
        .unwrap();
        let (checks, transcripts) = (Arc::default(), Arc::default());
        e.set_transcriber(Some(Box::new(Mock {
            checks: Arc::clone(&checks),
            transcripts: Arc::clone(&transcripts),
        })));
        let mut lab = Lab {
            e,
            dir,
            checks,
            transcripts,
        };
        lab.eval("project(fps=30, size=(320,180))\ntalk = load(\"talk.mp4\")\nother = load(\"other.mp4\")\nsilent = load(\"pal43.mp4\")");
        Some(lab)
    }

    fn eval(&mut self, code: &str) -> String {
        let r = self.e.eval(code, &EvalOpts::default(), &CancelToken::new());
        assert!(r.ok, "{}", r.text);
        r.text
    }

    fn ask(&mut self, args: Value) -> Reply {
        let req: InspectReq = serde_json::from_value(args).unwrap();
        self.e.inspect(&req, &CancelToken::new())
    }

    fn verify(&mut self, id: &str, from: f64, to: f64) -> Reply {
        self.ask(json!({ "q": "transcript", "id": id, "from": from, "to": to, "verify": true }))
    }

    /// Burn one file cue and return its `SUBTITLE_…` findings.
    fn caption(&mut self, from: f64, to: f64, text: &str) -> String {
        let stamp = |t: f64| format!("00:00:{:06.3}", t).replace('.', ",");
        let srt = format!("1\n{} --> {}\n{text}\n", stamp(from), stamp(to));
        std::fs::write(self.dir.join("subs.srt"), srt).unwrap();
        self.eval("subtitles(\"subs.srt\")");
        self.findings()
    }

    /// The line of the lint reply about the comparison.
    fn compared(&mut self) -> String {
        let r = self.ask(json!({ "q": "lint", "limit": 100 }));
        let line = r.text.lines().find(|l| l.starts_with("subtitles: "));
        line.unwrap_or_default().to_string()
    }

    fn findings(&mut self) -> String {
        let r = self.ask(json!({ "q": "lint", "limit": 100 }));
        let lines: Vec<&str> = r
            .text
            .lines()
            .filter(|l| l.contains("SUBTITLE_UNC"))
            .collect();
        lines.join("\n")
    }
}

#[test]
fn a_check_shows_what_holds_up_and_is_cached() {
    let Some(mut lab) = Lab::new("hearing-reply") else {
        return;
    };
    let r = lab.verify("talk", 9.9, 12.1);
    assert!(r.ok, "{}", r.text);
    let lines: Vec<&str> = r.text.lines().collect();
    assert!(
        lines[0]
            .starts_with("checked speech of talk 00:09.900-00:12.100: 6 passes by mock 1.0 (took "),
        "{}",
        r.text
    );
    assert_eq!(
        lines[1..6],
        [
            "А [? бегать 3 | двигать 3] начинаешь вроде неплохо",
            "words: 4 confirmed, 1 NOT confirmed [? word passes | ...]; 6 of 6 passes heard speech",
            "confirmed, source seconds: 10.00-10.40 А | 10.80-12.00 начинаешь вроде неплохо",
            "passes (words outside the range in parentheses):",
            "  p0 +0.3s: А двигать начинаешь вроде неплохо",
        ],
        "{}",
        r.text
    );
    assert!(
        lines[11].starts_with("The word at [? ...] is unknown and breaks the line")
            && lines[11].contains("never pick the variant that fits the meaning")
            && lines[11].contains("an unbroken run of confirmed words")
            && !lines[11].contains("(? ...)")
            && lines[11].contains("not proof"),
        "{}",
        r.text
    );
    assert_eq!(lines.len(), 12);
    assert_eq!(r.data["slots"][1]["confirmed"], Value::Null);
    assert_eq!(r.data["slots"][1]["variants"][0]["passes"], 3);
    assert_eq!(r.data["slots"][2]["confirmed"], "начинаешь");
    assert_eq!(r.data["passes"].as_array().unwrap().len(), 6);
    assert_eq!(
        (&r.data["confirmed"], &r.data["unconfirmed"]),
        (&json!(4), &json!(1))
    );

    // The same range again, however it is written, is not recognised again.
    let again = lab.ask(json!({ "q": "transcript", "id": "talk", "from": "9900ms", "to": "00:12.1", "verify": true }));
    assert!(
        again.text.lines().next().unwrap().ends_with("(cached)"),
        "{}",
        again.text
    );
    assert_eq!(again.data, r.data);
    assert_eq!(lab.checks.load(Ordering::SeqCst), 1);
    assert_eq!(
        lab.transcripts.load(Ordering::SeqCst),
        0,
        "no transcript is made"
    );
    // Another range is another check.
    assert!(lab.verify("talk", 13.9, 15.4).ok);
    assert_eq!(lab.checks.load(Ordering::SeqCst), 2);

    // Few passes hear speech; none does.
    let r = lab.verify("talk", 19.9, 21.0);
    assert!(
        r.text.contains("words: 0 confirmed, 2 NOT confirmed")
            && r.text
                .contains("1 of 6 passes heard speech - fewer than the 3 a word needs")
            && r.text.contains("Nothing here can be captioned as heard"),
        "{}",
        r.text
    );
    let r = lab.verify("talk", 24.0, 26.0);
    assert!(
        r.ok && r
            .text
            .contains("\nNO SPEECH: no pass heard a word in this range\n")
            && r.text.contains("  p5 +2.5s: -\n")
            && r.text.ends_with("ask the owner what is said."),
        "{}",
        r.text
    );

    // Only inventions, as over music.
    let r = lab.verify("other", 16.5, 18.3);
    assert!(
        r.text.contains("NO SPEECH")
            && r.text
                .contains("  p0 +0.3s: (only invented words, dropped)\n"),
        "{}",
        r.text
    );
    assert_eq!(r.data["passes"][0]["dropped"], 2);
    // Confirmed by three passes while the others heard no speech.
    let r = lab.verify("other", 22.5, 24.3);
    assert!(
        r.text
            .contains("\nтонко{3 of 6} слышно{3 of 6}\nwords: 2 confirmed, 0 NOT")
            && r.text.contains("; 3 of 6 passes heard speech")
            && r.text.contains("\nTHIN SUPPORT: 2 confirmed words")
            && r.text
                .contains("listen to the place or ask the owner before captioning this line")
            && !r.text.contains("Caption these words"),
        "{}",
        r.text
    );
    assert_eq!(
        (&r.data["thin"], &r.data["slots"][0]["thin"]),
        (&json!(2), &json!(true))
    );
    // Confirmed against one pass with another word; silence of a pass is not marked.
    let r = lab.verify("talk", 29.5, 31.7);
    assert!(
        r.text.contains("\nраз{5 of 6} ну три\n")
            && r.text
                .contains("; word{n of 6}: confirmed by n passes, one heard another word;")
            && r.text
                .contains("\nCaption these words in this order: no rewording")
            && !r.text.contains("THIN"),
        "{}",
        r.text
    );
    // A word that one pass adds is lighter than a real rival.
    let r = lab.verify("talk", 33.5, 35.7);
    assert!(
        !r.text.contains("{n of")
            && r.text.contains("\nвсё (? то 1) тут\n")
            && r.text.contains("1 of them (? ...)")
            && r.text
                .contains("\nconfirmed, source seconds: 34.00-35.20 всё тут\n")
            && r.text
                .contains("Leave out (? ...), a word most passes did not hear; the words around it may be joined"),
        "{}",
        r.text
    );

    // Once there is an ordinary transcript, a difference is shown; agreement is not repeated.
    assert!(
        !lab.verify("talk", 9.9, 12.1)
            .text
            .contains("ordinary transcript")
    );
    assert!(lab.ask(json!({ "q": "transcript", "id": "talk" })).ok);
    let r = lab.verify("talk", 9.9, 12.1);
    assert!(
        r.text.contains("the ordinary transcript (one run, weaker evidence) says: А двигать начинаешь вроде неплохо\n"),
        "{}",
        r.text
    );
    assert!(
        !lab.verify("talk", 13.9, 15.4)
            .text
            .contains("ordinary transcript")
    );
}

#[test]
fn wrong_calls_are_refused_before_the_model_runs() {
    let Some(mut lab) = Lab::new("hearing-errors") else {
        return;
    };
    let call = |extra: Value| {
        let mut v = json!({ "q": "transcript", "id": "talk", "from": 1, "to": 3, "verify": true });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    for (extra, want) in [
        (json!({ "q": "lint" }), "goes with q=transcript, not q=lint"),
        (json!({ "q": null }), "goes with q=transcript, not q=status"),
        (json!({ "id": null }), "needs id="),
        (json!({ "to": null }), "needs both from= and to="),
        (json!({ "from": null }), "needs both from= and to="),
        (json!({ "id": "nope" }), "no asset 'nope'"),
        (json!({ "id": "silent" }), "has no audio stream"),
        (json!({ "from": 3 }), "is not a range"),
        (json!({ "from": -1 }), "is not a range"),
        (
            json!({ "to": 41 }),
            "runs past the sound of 'talk', which ends at 40",
        ),
        (
            json!({ "to": 26.1 }),
            "at most 25s at once, this range is 25.1s: make one call per spoken line",
        ),
        (json!({ "to": 1.1 }), "too short to hold a word"),
        (json!({ "to": "3 parsecs" }), "unknown time unit"),
    ] {
        let r = lab.ask(call(extra.clone()));
        assert!(
            !r.ok && r.text.starts_with("ERR ") && r.text.contains(want),
            "{extra}: {}",
            r.text
        );
    }
    assert_eq!(lab.checks.load(Ordering::SeqCst), 0);
    // Rounding at the end of the file is forgiven.
    assert!(lab.ask(call(json!({ "from": 38, "to": 40.05 }))).ok);

    // A cancelled check leaves nothing in the cache.
    let stop = CancelToken::new();
    stop.cancel();
    let req: InspectReq = serde_json::from_value(call(json!({}))).unwrap();
    let r = lab.e.inspect(&req, &stop);
    assert!(
        !r.ok && r.text.contains("speech check failed"),
        "{}",
        r.text
    );
    let before = lab.checks.load(Ordering::SeqCst);
    assert!(lab.verify("talk", 1.0, 3.0).ok);
    assert_eq!(lab.checks.load(Ordering::SeqCst), before + 1);

    lab.e.set_transcriber(None);
    let r = lab.verify("talk", 1.0, 3.0);
    assert!(
        !r.ok && r.text.contains("transcription unavailable: disabled"),
        "{}",
        r.text
    );
}

#[test]
fn an_ordinary_transcript_only_gains_the_hint() {
    let Some(mut lab) = Lab::new("hearing-hint") else {
        return;
    };
    let r = lab.ask(json!({ "q": "transcript", "id": "other", "from": 4, "to": 6 }));
    let lines: Vec<&str> = r.text.lines().collect();
    assert_eq!(
        lines[2..],
        [
            "lines: 1",
            "00:04.925-00:05.725 другой файл [speech 0 dB over background]",
            "before captioning a line, check its words: inspect(q=\"transcript\", id=\"other\", from=<start - 0.5>, to=<end + 0.5>, verify=true)"
        ],
        "{}",
        r.text
    );
    let same =
        lab.ask(json!({ "q": "transcript", "id": "other", "from": 4, "to": 6, "verify": false }));
    assert_eq!(same.data, r.data);
    let keys: Vec<&String> = r.data.as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 4, "{keys:?}");
    assert_eq!(lab.checks.load(Ordering::SeqCst), 0);
    // No words, nothing to caption.
    let r = lab.ask(json!({ "q": "transcript", "id": "other", "from": 20, "to": 22 }));
    assert!(r.ok && !r.text.contains("before captioning"), "{}", r.text);
}

#[test]
fn file_cues_are_compared_with_the_check() {
    let Some(mut lab) = Lab::new("hearing-lint") else {
        return;
    };
    // Source 9..13 s at 2 s of the timeline: "А" at 3.0, "бегать|двигать" at 3.4, … to 5.0.
    lab.eval("c = talk | trim(9s, 13s)\ntimeline(gap(2s), c)");
    // Not checked: nothing is known, nothing is said (file cues are the agent's own).
    assert_eq!(lab.caption(3.0, 5.0, "А двигать начинаешь"), "");
    // A new check shows up at once, without an edit.
    assert!(lab.verify("talk", 9.9, 12.1).ok);
    let f = lab.findings();
    assert!(
        f.starts_with("WARN SUBTITLE_UNCONFIRMED cue1 [00:03.000..00:05.000]: not confirmed by the speech check: \"двигать\" (passes heard: [? бегать 3 | двигать 3])."),
        "{f}"
    );
    assert!(
        f.contains("correct subs.srt and run subtitles(...) again"),
        "{f}"
    );
    assert_eq!(f.lines().count(), 1, "{f}");
    // Not burned: just the same.
    lab.eval("subtitles(\"subs.srt\", burn=false)");
    assert_eq!(lab.findings(), f);

    // Words that hold up, in any case and punctuation, whole or in part.
    for text in [
        "начинаешь, вроде неплохо!",
        "Вроде\nнеплохо",
        "— Начинаешь…",
    ] {
        assert_eq!(lab.caption(3.0, 5.0, text), "", "{text}");
    }
    // Early, late, long.
    for (a, b) in [(3.4, 4.6), (4.1, 5.4), (3.0, 7.5), (2.6, 4.8)] {
        assert_eq!(lab.caption(a, b, "начинаешь вроде неплохо"), "", "{a}-{b}");
    }
    for shift in -3..=3 {
        let d = shift as f64 * 0.1;
        let text = "начинаешь вроде неплохо";
        assert_eq!(lab.caption(3.8 + d, 5.0 + d, text), "", "shifted by {d}");
        assert_eq!(lab.caption(3.8 + d, 5.0 - d, text), "", "cut by {d}");
    }
    // A word no pass heard, between confirmed ones, at the end, and in a cue that is held
    // longer than the check reaches.
    let f = lab.caption(3.0, 5.0, "начинаешь очень неплохо");
    assert!(f.contains("\"очень\" (passes heard: вроде)."), "{f}");
    let f = lab.caption(3.0, 5.0, "начинаешь вроде хорошо");
    assert!(f.contains("\"хорошо\" (passes heard: неплохо; only at the edge of the checked range 9.9-12.1, where words are cut: a range 0.5 s wider on both sides decides)."), "{f}");
    let f = lab.caption(3.0, 6.0, "начинаешь вроде очень хорошо");
    assert!(
        f.contains("\"очень хорошо\" (passes heard: неплохо; only at the edge"),
        "{f}"
    );
    let f = lab.caption(3.0, 5.0, "вроде неплохо бежим");
    assert!(
        f.contains("\"бежим\" (passes heard: nothing there; only at the edge"),
        "{f}"
    );

    // Muted: V1 says nothing under this cue.
    lab.eval("c = c | mute");
    assert_eq!(lab.caption(3.0, 5.0, "А двигать начинаешь"), "");
}

#[test]
fn cues_are_followed_through_speed_cuts_and_partial_checks() {
    let Some(mut lab) = Lab::new("hearing-map") else {
        return;
    };
    // Twice as fast: source 13..17 s plays in 2 s, "ещё что-то пошло" at 0.5..1.1 s.
    lab.eval("c = talk | trim(13s, 17s) | speed(2)\ntimeline(c)");
    assert!(lab.verify("talk", 13.9, 15.4).ok);
    for text in ["ещё что-то пошло", "Еще что то пошло"] {
        assert_eq!(lab.caption(0.5, 1.1, text), "", "{text}");
    }
    let f = lab.caption(0.5, 1.1, "ещё кто-то пошло");
    assert!(f.contains("\"кто-то\" (passes heard: что-то)."), "{f}");

    // One cue over two clips, the second not checked: only the first is judged.
    lab.eval("c = talk | trim(10.7s, 12.2s)\nd = other | trim(4.8s, 6s)\ntimeline(c, d)\nremove_subtitles()");
    assert!(lab.verify("talk", 9.9, 12.1).ok);
    assert_eq!(
        lab.caption(0.1, 2.4, "начинаешь вроде неплохо, другой файл"),
        ""
    );
    assert_eq!(
        lab.caption(0.1, 2.4, "начинаешь вроде неплохо, другая фраза"),
        ""
    );
    let f = lab.caption(0.1, 2.4, "начинаешь очень неплохо, другая фраза");
    assert!(
        f.contains("\"очень\" (passes heard: вроде).") && !f.contains("фраза"),
        "{f}"
    );
    // Then the second is checked as well.
    assert!(lab.verify("other", 4.8, 6.0).ok);
    let f = lab.findings();
    assert!(
        f.contains("\"очень\" (passes heard: вроде), \"другая фраза\" (passes heard: другой файл; only at the edge of the checked range 4.8-6,"),
        "{f}"
    );
    assert_eq!(
        lab.caption(0.1, 2.4, "начинаешь вроде неплохо, другой файл"),
        ""
    );

    // The cue starts before the checked range: its first word was heard by the wide passes
    // only and is not judged.
    lab.eval("c = talk | trim(9s, 13s)\ntimeline(c)\nremove_subtitles()");
    lab.eval("e = other | trim(0, 1s)");
    let dir = lab.dir.join(".cache/v1/media");
    for d in std::fs::read_dir(dir).unwrap().flatten() {
        for f in std::fs::read_dir(d.path()).unwrap().flatten() {
            if f.file_name().to_string_lossy().starts_with("hearing-") {
                std::fs::remove_file(f.path()).unwrap();
            }
        }
    }
    assert!(lab.verify("talk", 11.2, 12.1).ok);
    assert_eq!(lab.caption(1.8, 3.0, "начинаешь вроде неплохо"), "");
    let f = lab.caption(1.8, 3.0, "начинаешь очень неплохо");
    assert!(
        f.contains("\"очень\" (passes heard: вроде; only at the edge"),
        "{f}"
    );
    // A wider check that overlaps the first: a word that one of them confirms is fine.
    assert!(lab.verify("talk", 9.9, 11.9).ok);
    assert_eq!(lab.caption(1.8, 3.0, "начинаешь вроде неплохо"), "");
    let f = lab.caption(1.0, 3.0, "а двигать начинаешь вроде неплохо");
    assert!(
        f.contains("\"двигать\" (passes heard: [? бегать 3 | двигать 3])."),
        "{f}"
    );
}

#[test]
fn checking_other_ranges_does_not_clear_a_warning() {
    let Some(mut lab) = Lab::new("hearing-dispute") else {
        return;
    };
    // 28.0-30.0 s of the source is 1.0-3.0 s of the timeline.
    lab.eval("c = other | trim(27s, 31s)\ntimeline(c)");
    let text = "мы будем бегать завтра утром";
    assert!(lab.verify("other", 27.4, 30.5).ok);
    assert_eq!(lab.caption(1.0, 3.0, text), "", "confirmed by one check");
    assert!(lab.verify("other", 27.0, 31.0).ok);
    let f = lab.findings();
    assert!(
        f.contains("\"бегать\" (passes heard: [? бегать 3 | бежать 3]; checks disagree: source 27.4-30.5 confirms it, 27-31 does not)"),
        "{f}"
    );
    assert!(
        f.contains("checking another range does not clear this"),
        "{f}"
    );
    assert_eq!(f.matches("passes heard").count(), 1, "{f}");
    // Yet another check that confirms it changes nothing.
    assert!(lab.verify("other", 27.5, 30.6).ok);
    assert!(
        lab.findings()
            .contains("source 27.4-30.5, 27.5-30.6 confirms it")
    );
    assert_eq!(lab.caption(1.0, 3.0, "завтра утром"), "");

    // A word at the edge of one check: that check counts while it is the only one.
    lab.eval("c = other | trim(11s, 15s)\ntimeline(c)\nremove_subtitles()");
    let text = "там бегать дальше";
    assert!(lab.verify("other", 12.3, 14.0).ok);
    let f = lab.caption(1.0, 2.2, text);
    assert!(f.contains("\"бегать\"") && !f.contains("disagree"), "{f}");
    // Another check with the word at its edge confirms it: that does not clear it either.
    assert!(
        lab.verify("other", 12.05, 14.0)
            .text
            .contains("\nтам бегать дальше\n")
    );
    let f = lab.findings();
    assert!(
        f.contains("only at the edge of the checked range 12.3-14, where words are cut: a range 0.5 s wider on both sides decides")
            && f.contains("only a word at the edge of a check can be cleared by a wider one"),
        "{f}"
    );
    assert!(lab.verify("other", 11.5, 14.0).ok);
    assert_eq!(
        lab.findings(),
        "",
        "the check with room around the word decides"
    );
}

#[test]
fn a_word_heard_after_the_range_does_not_excuse_it_elsewhere() {
    let Some(mut lab) = Lab::new("hearing-outside") else {
        return;
    };
    // 32.0-34.0 s of the source is 1.0-3.0 s of the timeline; "потом" lies after the range and
    // only the wide passes hear it.
    lab.eval("c = other | trim(31s, 35s)\ntimeline(c)");
    let r = lab.verify("other", 31.5, 33.5);
    assert!(r.text.contains("(потом)"), "{}", r.text);
    assert_eq!(lab.caption(1.0, 3.0, "мы идём вместе домой потом"), "");
    assert_eq!(
        lab.compared(),
        "subtitles: 1 of 1 cues compared with speech checks, 1 words not judged (unchecked or missing V1 sound, a cut, or said outside the cue)"
    );
    for text in ["мы потом вместе домой", "мы потом вместе домой потом"]
    {
        let f = lab.caption(1.0, 3.0, text);
        assert!(f.contains("\"потом\" (passes heard: идём)."), "{text}: {f}");
    }
}

#[test]
fn lint_says_how_many_cues_were_compared() {
    let Some(mut lab) = Lab::new("hearing-coverage") else {
        return;
    };
    lab.eval("c = talk | trim(9s, 13s)\nd = other | trim(22s, 26s)\ntimeline(c, d)");
    assert_eq!(lab.compared(), "", "no subtitles");
    let srt = "1\n00:00:01,800 --> 00:00:03,000\nначинаешь вроде неплохо\n\n2\n00:00:05,000 --> 00:00:05,800\nтонко слышно\n";
    std::fs::write(lab.dir.join("two.srt"), srt).unwrap();
    lab.eval("subtitles(\"two.srt\")");
    let line = "subtitles: 0 of 2 cues compared with speech checks: no check covers them";
    assert!(lab.compared().starts_with(line), "{}", lab.compared());
    assert!(lab.verify("talk", 9.5, 12.5).ok);
    let line = "subtitles: 1 of 2 cues compared with speech checks, all words confirmed";
    assert_eq!(lab.compared(), format!("{line}; 1 not covered by a check"));
    assert_eq!(lab.findings(), "", "a line of the report, not a finding");
    assert!(lab.verify("other", 22.5, 24.3).ok);
    assert_eq!(
        lab.compared(),
        "subtitles: 2 of 2 cues compared with speech checks, all words confirmed, 2 confirmed words with THIN SUPPORT: listen or ask the owner"
    );
    // A cue without V1 sound is not compared.
    lab.eval("d = d | mute");
    assert_eq!(lab.compared(), format!("{line}; 1 without V1 sound"));
    lab.eval("c = c | mute");
    assert_eq!(lab.compared(), "");
    lab.eval("c = talk | trim(9s, 13s)");
    lab.caption(1.8, 3.0, "начинаешь очень неплохо");
    assert_eq!(
        lab.compared(),
        "subtitles: 1 of 1 cues compared with speech checks, 1 with words not confirmed"
    );
}

#[test]
fn words_without_v1_sound_or_behind_a_cut_are_not_judged() {
    let Some(mut lab) = Lab::new("hearing-silence") else {
        return;
    };
    // The cue crosses from a checked clip into a muted one, or into a gap: the rest may be a
    // voice-over.
    assert!(lab.verify("talk", 9.5, 12.5).ok);
    lab.eval(
        "c = talk | trim(9s, 12.2s)\nd = other | trim(4s, 7s) | mute\ne = other | trim(0, 2s)",
    );
    for tail in ["d", "gap(3s), e"] {
        lab.eval(&format!("timeline(c, {tail})\nremove_subtitles()"));
        let f = lab.caption(1.8, 5.0, "начинаешь вроде неплохо а дальше голос");
        assert_eq!(f, "", "{tail}");
        assert!(lab.compared().contains(" 3 words not judged"), "{tail}");
        let f = lab.caption(1.8, 5.0, "начинаешь очень неплохо а дальше голос");
        assert!(f.contains("\"очень\" (passes heard: вроде)."), "{f}");
    }

    // The second "мы" is cut out: a caption that keeps it is not confirmed.
    lab.eval("c = other | trim(35s, 36.4s)\nd = other | trim(36.8s, 39s)\ntimeline(c, d)\nremove_subtitles()");
    assert!(lab.verify("other", 35.5, 38.0).ok);
    let done = "subtitles: 1 of 1 cues compared with speech checks, all words confirmed";
    assert_eq!(lab.caption(1.0, 2.2, "мы пошли туда"), "");
    assert_eq!(lab.compared(), done);
    let f = lab.caption(1.0, 2.2, "мы мы пошли туда");
    assert!(f.contains("\"мы\" (passes heard: nothing there)"), "{f}");
    lab.eval("c = other | trim(35s, 36.8s)\nd = other | trim(37.2s, 39s)\ntimeline(c, d)");
    let f = lab.caption(1.0, 2.2, "мы мы пошли туда");
    assert!(
        f.contains("\"пошли\" (passes heard: nothing there)."),
        "{f}"
    );
    // Cut through the middle: word times are too rough to call it wrong, and it does not count
    // as confirmed.
    lab.eval("c = other | trim(35s, 36.96s)\ntimeline(c, d)");
    assert_eq!(lab.caption(1.0, 2.2, "мы мы пошли туда"), "");
    assert!(
        lab.compared().contains(" 1 words not judged"),
        "{}",
        lab.compared()
    );

    // Descriptions of sounds are no words.
    lab.eval("c = other | trim(35s, 36.4s)\nd = other | trim(36.8s, 39s)\ntimeline(c, d)");
    assert_eq!(
        lab.caption(1.0, 2.2, "[музыка] мы (смеётся) пошли туда"),
        ""
    );
    assert_eq!(lab.compared(), done);
    // Neither are speaker labels; another word before a colon is one.
    for text in ["Анна: мы пошли туда", "— Speaker 1: Мы пошли\nОЛЕГ: туда"]
    {
        assert_eq!(lab.caption(1.0, 2.2, text), "", "{text}");
        assert_eq!(lab.compared(), done, "{text}");
    }
    let f = lab.caption(1.0, 2.2, "мы бежим: пошли туда");
    assert!(f.contains("\"бежим\""), "{f}");
    lab.caption(1.0, 2.2, "[музыка]");
    assert_eq!(lab.compared(), "");
}

#[test]
fn the_ends_of_a_cue_look_further_out_for_their_words() {
    let Some(mut lab) = Lab::new("hearing-far") else {
        return;
    };
    // "А ? начинаешь вроде неплохо" at 1.0-3.0 s.
    lab.eval("c = talk | trim(9s, 13s)\ntimeline(c)");
    assert!(lab.verify("talk", 9.0, 13.0).ok);
    // "неплохо" starts 1.2 s after this cue ends: not "nothing there", and not confirmed.
    assert_eq!(lab.caption(1.0, 1.4, "а неплохо"), "");
    assert!(
        lab.compared().contains(" 1 words not judged"),
        "{}",
        lab.compared()
    );
    // "вроде" ends 0.8 s before the cue.
    assert_eq!(lab.caption(3.4, 3.9, "вроде"), "");
    // Too far away; a word nobody said; another word was heard in its place.
    for (from, to, text, heard) in [
        (3.8, 3.99, "начинаешь", "nothing there"),
        (3.4, 3.9, "бежим", "nothing there"),
        (1.3, 2.0, "неплохо", "[? бегать 3"),
    ] {
        let f = lab.caption(from, to, text);
        assert!(
            f.contains(&format!("(passes heard: {heard}")),
            "{text}: {f}"
        );
    }
}

#[test]
fn a_transcript_cue_stays_unchecked_until_all_its_words_are() {
    let Some(mut lab) = Lab::new("hearing-part") else {
        return;
    };
    assert!(lab.ask(json!({ "q": "transcript", "id": "other" })).ok);
    lab.eval("c = other | trim(31s, 35s)\ntimeline(c)\nsubtitles(from=other)");
    // Three of five words.
    assert!(lab.verify("other", 31.5, 33.2).ok);
    let f = lab.findings();
    assert!(
        f.contains("SUBTITLE_UNCHECKED subtitles: 1 of 1 burned cues") && !f.contains("WARN"),
        "{f}"
    );
    let call = f.split("cue1 with ").nth(1).unwrap();
    assert!(call.contains("from=31.4, to=34.5"), "{call}");
    assert!(lab.verify("other", 31.4, 34.5).ok);
    assert_eq!(lab.findings(), "");

    // A cue over two clips: the call is for the one that was not checked.
    // although it has the smaller part.
    assert!(lab.ask(json!({ "q": "transcript", "id": "talk" })).ok);
    lab.eval("c = other | trim(31s, 33.2s)\nd = talk | trim(14s, 14.8s)\ntimeline(c, d)\nsubtitles(from=\"timeline\")");
    let f = lab.findings();
    assert!(
        f.contains("1 of 1 burned cues")
            && f.contains("cue1 with inspect(q=\"transcript\", id=\"talk\", from=13.5,"),
        "{f}"
    );
}

#[test]
fn transcript_cues_ask_for_a_check_and_then_show_its_result() {
    let Some(mut lab) = Lab::new("hearing-cues") else {
        return;
    };
    assert!(lab.ask(json!({ "q": "transcript", "id": "talk" })).ok);
    lab.eval("c = talk | trim(9s, 16s)\ntimeline(c)\nsubtitles(from=talk)");
    let f = lab.findings();
    assert!(
        f.starts_with("INFO SUBTITLE_UNCHECKED subtitles: 2 of 2 burned cues"),
        "{f}"
    );
    let call = f.split("cue1 with ").nth(1).unwrap();
    assert_eq!(
        call,
        "inspect(q=\"transcript\", id=\"talk\", from=9.4, to=12.5, verify=true)"
    );
    assert!(lab.verify("talk", 9.7, 12.2).ok);
    let f = lab.findings();
    assert!(
        f.contains("WARN SUBTITLE_UNCONFIRMED cue1") && f.contains("\"двигать\""),
        "{f}"
    );
    assert!(
        f.contains("export(kind=\"subtitles\", out=\"fixed.srt\")"),
        "{f}"
    );
    assert!(
        f.contains("INFO SUBTITLE_UNCHECKED subtitles: 1 of 2 burned cues")
            && f.contains("cue2 with"),
        "{f}"
    );
    assert!(lab.verify("talk", 13.7, 15.4).ok);
    let f = lab.findings();
    assert!(!f.contains("UNCHECKED") && !f.contains("cue2"), "{f}");
    // Lint never starts a check.
    assert_eq!(lab.checks.load(Ordering::SeqCst), 2);
    // Exported only: no reminder, but what is known to be wrong stays.
    lab.eval("subtitles(from=talk, burn=false)");
    assert!(lab.findings().starts_with("WARN SUBTITLE_UNCONFIRMED cue1"));
    lab.eval("lint_policy(ignore=[\"SUBTITLE_UNCONFIRMED\"])");
    assert_eq!(lab.findings(), "");
}

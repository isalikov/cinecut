//! Transcription through the whisper.cpp backend.
//!
//! - Always (Unix): a stub `whisper-cli` that records its arguments and the WAV it was given
//!   and answers with whisper.cpp's real JSON format. Checks that long measured silences are
//!   not sent to the model, that the WAV is 16 kHz mono, that word times map back to source
//!   time, that transcripts are cached, and the error paths.
//! - Always (Unix): a stub that answers differently per pass, for `verify=true`.
//! - With `CINECUT_WHISPER_MODEL` (a real model) and macOS `say`: real speech after 2 s of
//!   silence; the first word must start where the speech starts.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, InspectReq};
use cinecut_media::{CancelToken, WhisperCpp};
use std::path::{Path, PathBuf};
use std::process::Command;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).expect("fs policy"),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .expect("engine")
}

fn transcript(e: &mut Engine, id: &str) -> cinecut_engine::Reply {
    e.inspect(
        &InspectReq {
            q: Some("transcript".into()),
            id: Some(id.into()),
            ..Default::default()
        },
        &CancelToken::new(),
    )
}

fn ffmpeg(args: &[&str]) {
    let st = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y"])
        .args(args)
        .status()
        .unwrap();
    assert!(st.success(), "ffmpeg {args:?}");
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

#[cfg(unix)]
#[test]
fn whisper_backend_with_a_stub_binary() {
    use std::os::unix::fs::PermissionsExt;
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("transcript-stub");
    // 1.5 s tone, 2 s digital silence, 1.5 s tone.
    let talk = dir.join("talk.m4a");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=f=300:sample_rate=48000:d=1.5",
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=mono:d=2",
        "-f",
        "lavfi",
        "-i",
        "sine=f=300:sample_rate=48000:d=1.5",
        "-filter_complex",
        "[0:a][1:a][2:a]concat=n=3:v=0:a=1[a]",
        "-map",
        "[a]",
        "-c:a",
        "aac",
        talk.to_str().unwrap(),
    ]);
    let log = dir.join("stub-log");
    std::fs::create_dir_all(&log).unwrap();
    let stub = dir.join("whisper-cli");
    // Words at 0.1 s and 1.8 s of the joined audio (whisper.cpp 1.9.6 JSON layout).
    let json = r#"{"result":{"language":"en"},"transcription":[{"offsets":{"from":0,"to":0},"text":"","tokens":[{"text":"[_BEG_]","p":0.9}]},{"offsets":{"from":100,"to":600},"text":" Hello","tokens":[{"text":" Hello","p":0.8}]},{"offsets":{"from":1800,"to":2300},"text":" world.","tokens":[{"text":" world","p":0.6},{"text":".","p":0.4}]}]}"#;
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "whisper.cpp version: 0.0-stub"; exit 0; fi
echo "$@" > '{log}/args.txt'
echo x >> '{log}/calls.txt'
wav=""; out=""
while [ $# -gt 0 ]; do
  case "$1" in
    -f) wav="$2"; shift ;;
    -of) out="$2"; shift ;;
  esac
  shift
done
cp "$wav" '{log}/seen.wav'
cat > "$out.json" <<'JSON'
{json}
JSON
"#,
        log = log.display()
    );
    std::fs::write(&stub, script).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let model = dir.join("ggml-stub.bin");
    std::fs::write(&model, b"not a real model").unwrap();

    let c = CancelToken::new();
    let mut e = engine(&dir);
    assert!(
        e.eval(
            "talk = load(\"talk.m4a\")\npal = load(\"pal43.mp4\")",
            &EvalOpts::default(),
            &c
        )
        .ok
    );
    let ffmpeg_path = e.backend().unwrap().ffmpeg.clone();
    let w = WhisperCpp::new(stub.clone(), model.clone(), ffmpeg_path, "auto")
        .unwrap()
        .with_lock(dir.join("whisper.lock"));
    e.set_transcriber(Some(Box::new(w)));
    assert!(
        e.doctor()
            .text
            .contains("transcription: whisper.cpp 0.0-stub ggml-stub.bin")
    );

    let r = transcript(&mut e, "talk");
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text.starts_with(
            "transcript of talk (en): 2 words by whisper.cpp 0.0-stub ggml-stub.bin (transcribed in"
        ),
        "{}",
        r.text
    );
    // The 2 s silence (1.5..3.5) minus 0.2 s padding on each side was not sent: the joined
    // audio is 1.7 + 1.7 s, so 1.8 s on it is 3.4 s in the source.
    assert!(
        r.text
            .contains("lines: 2\n00:00.100-00:00.600 Hello\n00:03.400-00:03.900 world."),
        "{}",
        r.text
    );
    assert!(
        r.text
            .contains("not transcribed (measured silence): 00:01.700-00:03.300"),
        "{}",
        r.text
    );
    let words = r.data["words"].as_array().unwrap();
    let t = |i: usize, k: &str| words[i][k].as_f64().unwrap();
    assert!(
        (t(0, "start") - 0.1).abs() < 0.03 && (t(1, "start") - 3.4).abs() < 0.03,
        "{words:?}"
    );
    assert!((words[1]["conf"].as_f64().unwrap() - 0.5).abs() < 1e-6);

    // What whisper.cpp received.
    let args = std::fs::read_to_string(log.join("args.txt")).unwrap();
    for a in ["-ml 1", "-sow", "-ojf", "-l auto", "-np"] {
        assert!(args.contains(a), "missing {a} in {args}");
    }
    assert!(args.contains(model.to_str().unwrap()), "{args}");
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=sample_rate,channels,duration",
            "-of",
            "csv=p=0",
        ])
        .arg(log.join("seen.wav"))
        .output()
        .unwrap();
    let info = String::from_utf8_lossy(&probe.stdout);
    let fields: Vec<&str> = info.trim().split(',').collect();
    assert_eq!(&fields[..2], &["16000", "1"], "{info}");
    let dur: f64 = fields[2].parse().unwrap();
    assert!((dur - 3.4).abs() < 0.05, "joined speech regions: {dur} s");

    // Cached: the model is not run again.
    let r = transcript(&mut e, "talk");
    assert!(r.ok && r.text.contains("(cached)"), "{}", r.text);
    assert_eq!(
        std::fs::read_to_string(log.join("calls.txt"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(
        e.inspect(
            &InspectReq {
                q: Some("asset".into()),
                id: Some("talk".into()),
                ..Default::default()
            },
            &c
        )
        .text
        .contains("transcript: 2 words, language en by whisper.cpp 0.0-stub ggml-stub.bin")
    );

    // Errors: no audio stream; no backend (never a made-up transcript).
    let r = transcript(&mut e, "pal");
    assert!(
        !r.ok && r.text.contains("has no audio stream"),
        "{}",
        r.text
    );
    e.set_transcriber(None);
    let r = transcript(&mut e, "talk");
    assert!(
        !r.ok && r.text.contains("transcription unavailable: disabled"),
        "{}",
        r.text
    );
}

/// `verify=true` through the real backend code: six cuts, one run of the program, one vote per
/// word; the cache; cancelling a running check.
#[cfg(unix)]
#[test]
fn checks_through_a_stub_binary() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("verify-stub");
    let (stub, model) = common::whisper_stub(&dir);
    let runs = || {
        std::fs::read_to_string(dir.join("runs.txt"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    let mut e = engine(&dir);
    assert!(
        e.eval(
            "red = load(\"red.mp4\")",
            &EvalOpts::default(),
            &CancelToken::new()
        )
        .ok
    );
    let ffmpeg_path = e.backend().unwrap().ffmpeg.clone();
    let w = WhisperCpp::new(stub, model, ffmpeg_path, "en")
        .unwrap()
        .with_lock(dir.join("whisper.lock"));
    e.set_transcriber(Some(Box::new(w)));
    let verify = |e: &mut Engine, to: f64, cancel: &CancelToken| {
        e.inspect(
            &InspectReq {
                q: Some("transcript".into()),
                id: Some("red".into()),
                from: Some(1.into()),
                to: Some(to.into()),
                verify: true,
                ..Default::default()
            },
            cancel,
        )
    };
    let c = CancelToken::new();
    let r = verify(&mut e, 2.4, &c);
    assert!(r.ok, "{}", r.text);
    assert!(
        r.text
            .contains("\nwe [? run 3 | walk 3] home\nwords: 2 confirmed, 1 NOT confirmed")
            && r.text.contains("\n  raw +0.3s: we run home\n")
            && r.text.contains("\n  speech band +2.5s: we walk home\n"),
        "{}",
        r.text
    );
    assert_eq!(runs(), 1, "all passes in one run");
    let r = verify(&mut e, 2.4, &c);
    assert!(r.ok && r.text.contains("(cached)"), "{}", r.text);
    assert_eq!(runs(), 1);

    // Cancelled while the program runs: it is stopped and nothing is cached.
    std::fs::write(dir.join("slow"), "").unwrap();
    let stop = CancelToken::new();
    let t0 = std::time::Instant::now();
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            while runs() < 2 && t0.elapsed().as_secs() < 30 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            stop.cancel();
        });
        verify(&mut e, 2.5, &stop)
    });
    assert!(
        !r.ok && r.text.contains("speech check failed"),
        "{}",
        r.text
    );
    assert!(t0.elapsed().as_secs() < 40, "{:?}", t0.elapsed());
    std::fs::remove_file(dir.join("slow")).unwrap();
    let r = verify(&mut e, 2.5, &c);
    assert!(r.ok && r.text.contains("(took "), "{}", r.text);
    assert_eq!(runs(), 3);
}

/// Real whisper.cpp: set CINECUT_WHISPER_MODEL to a ggml model (and have whisper-cli and
/// macOS `say`). Skipped otherwise.
#[test]
fn real_whisper_finds_words_where_the_speech_is() {
    if std::env::var_os("CINECUT_WHISPER_MODEL").is_none() || which("say").is_none() {
        eprintln!(
            "SKIPPED: set CINECUT_WHISPER_MODEL (and use macOS `say`) for the real whisper.cpp test"
        );
        return;
    }
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("transcript-real");
    let aiff = dir.join("speech.aiff");
    let st = Command::new("say")
        .arg("-o")
        .arg(&aiff)
        .arg("The quick brown fox jumps over the lazy dog.")
        .status()
        .unwrap();
    assert!(st.success());
    let speech = dir.join("speech.m4a");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=48000:cl=mono:d=2",
        "-i",
        aiff.to_str().unwrap(),
        "-filter_complex",
        "[1:a]aresample=48000,aformat=channel_layouts=mono[s];[0:a][s]concat=n=2:v=0:a=1[a]",
        "-map",
        "[a]",
        "-c:a",
        "aac",
        speech.to_str().unwrap(),
    ]);
    let c = CancelToken::new();
    let mut e = engine(&dir);
    assert!(
        e.eval("speech = load(\"speech.m4a\")", &EvalOpts::default(), &c)
            .ok
    );
    let r = transcript(&mut e, "speech");
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("by whisper.cpp"), "{}", r.text);
    let words: Vec<(f64, f64, String)> = r.data["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["start"].as_f64().unwrap(),
                w["end"].as_f64().unwrap(),
                w["text"]
                    .as_str()
                    .unwrap()
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect(),
            )
        })
        .collect();
    let texts: Vec<&str> = words.iter().map(|w| w.2.as_str()).collect();
    for w in ["quick", "brown", "fox", "lazy", "dog"] {
        assert!(texts.contains(&w), "missing '{w}' in {texts:?}");
    }
    // Speech starts after the 2 s of digital silence; whisper alone would put it at 0.
    assert!(
        (words[0].0 - 2.0).abs() <= 0.25,
        "first word at {:.2} s: {words:?}",
        words[0].0
    );
    assert!(
        words.windows(2).all(|w| w[0].0 <= w[1].0),
        "monotonic: {words:?}"
    );
    assert!(words.iter().all(|w| w.0 <= w.1 && w.1 <= 6.0));

    // phrase() on the real transcript selects exactly those words.
    let r = e.eval(
        "c = speech | phrase(\"lazy dog\")",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    let clip = &e.project().clips["c"];
    let lazy = words.iter().find(|w| w.2 == "lazy").unwrap();
    let dog = words.iter().find(|w| w.2 == "dog").unwrap();
    assert!(
        (clip.src_in.as_secs_f64() - lazy.0).abs() < 0.002,
        "{clip:?} {lazy:?}"
    );
    assert!(
        (clip.src_out.as_secs_f64() - dog.1).abs() < 0.002,
        "{clip:?} {dog:?}"
    );
}

//! Trim edits against real FFmpeg: rolling a cut, slipping a clip and trimming its ends show
//! exactly the expected source frames on each side of the cut (read through the frame code),
//! and the timeline keeps or ripples its length as each edit says.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use std::path::Path;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("trims.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn export(e: &mut Engine, out: &str) {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
}

fn codes(e: &Engine, file: &Path, frames: &[(i64, &'static str, u32)]) {
    for &(k, color, code) in frames {
        let t = Rate::fps(30).frames_to_time(k);
        let img =
            extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
        assert_eq!(
            (common::read_color(&img), common::read_framecode(&img)),
            (color, code),
            "{} frame {k}",
            file.display()
        );
    }
}

#[test]
fn roll_slip_and_trims_move_the_cut_exactly() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("trims");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
a = red | trim(0, 2s)
b = blue | trim(1s, 3s)
timeline(a, b)
"#,
    );
    // Roll the cut 10 frames later: a shows red 0..69, b starts at blue 40; length stays 120.
    let text = eval(&mut e, "roll(a, b, +10f)");
    assert!(
        text.contains("V1: a[00:00.000+70f] b[00:02.333+50f]"),
        "{text}"
    );
    export(&mut e, "roll.mp4");
    codes(
        &e,
        &dir.join("roll.mp4"),
        &[(69, "red", 69), (70, "blue", 40), (119, "blue", 89)],
    );

    // Slip b 5 frames earlier (blue 35..84 in the same place), trim a's head by 1 s (V1
    // ripples: a is red 30..69 from frame 0) and b's tail by 10 frames.
    let text = eval(
        &mut e,
        "slip(b, -5f)\na = a | trim_in(+1s)\nb = b | trim_out(-10f)",
    );
    assert!(
        text.contains("V1: a[00:00.000+40f] b[00:01.333+40f]"),
        "{text}"
    );
    export(&mut e, "trims.mp4");
    codes(
        &e,
        &dir.join("trims.mp4"),
        &[
            (0, "red", 30),
            (39, "red", 69),
            (40, "blue", 35),
            (79, "blue", 74),
        ],
    );
}

#[test]
fn markers_are_shown_listed_and_saved() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("markers");
    let mut e = engine(&dir);
    let text = eval(
        &mut e,
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\ntimeline(red | trim(0, 3s))\nmarker(2s, \"outro\")\nmarker(0.5s, \"title\")",
    );
    assert!(text.contains("V1: 1 clip; 2 markers"), "{text}");
    assert!(
        text.contains("markers: 00:00.500 title, 00:02.000 outro"),
        "{text}"
    );
    let r = e.inspect(
        &cinecut_engine::InspectReq {
            q: Some("timeline".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(
        r.text
            .contains("markers: 2\n1. 00:00.500 title\n2. 00:02.000 outro"),
        "{}",
        r.text
    );
    let markers = e.project().markers.clone();
    drop(e);
    let file = std::fs::read_to_string(dir.join("trims.cinecut")).unwrap();
    assert!(
        file.contains("\"markers\"") && file.contains("\"outro\""),
        "{file}"
    );
    assert_eq!(engine(&dir).project().markers, markers);
}

#[test]
fn sequences_render_in_place_and_follow_their_definition() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("sequences");
    let mut e = engine(&dir);
    // s = red 0..1 s + blue 2..3 s, played twice around a red clip.
    let text = eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
s = sequence(red | trim(0, 1s), blue | trim(2s, 3s))
mid = red | trim(3s, 3.5s)
timeline(s, mid, s)
"#,
    );
    assert!(
        text.contains("V1: s/clip_1[00:00.000+30f] s/clip_2[00:01.000+30f] mid[00:02.000+15f] s/clip_1[00:02.500+30f]"),
        "{text}"
    );
    export(&mut e, "seq.mp4");
    codes(
        &e,
        &dir.join("seq.mp4"),
        &[
            (0, "red", 0),
            (30, "blue", 60),
            (60, "red", 90),
            (75, "red", 0),
            (105, "blue", 60),
        ],
    );
    // Redefining s changes both uses.
    eval(&mut e, "s = sequence(blue | trim(0, 0.5s))");
    export(&mut e, "seq2.mp4");
    codes(
        &e,
        &dir.join("seq2.mp4"),
        &[
            (0, "blue", 0),
            (15, "red", 90),
            (30, "blue", 0),
            (44, "blue", 14),
        ],
    );
}

#[test]
fn dense_sheets_decode_in_one_pass_with_the_same_frames() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("dense");
    let e = engine(&dir);
    let file = dir.join("red.mp4");
    let c = CancelToken::new();
    // 12 picks 0.3 s apart (one sequential pass), unsorted, between frames: the same frames
    // as one seek each, in the order asked.
    let times: Vec<cinecut_model::Time> = (0..12)
        .rev()
        .map(|i| cinecut_model::Time::from_millis(110 + 300 * i))
        .collect();
    let dense =
        cinecut_media::decode::extract_frames(e.backend().unwrap(), &file, &times, 160, 90, &c);
    for (t, img) in times.iter().zip(dense) {
        let one = extract_frame(e.backend().unwrap(), &file, *t, 160, 90, &c).unwrap();
        let img = img.unwrap();
        assert_eq!(
            common::read_framecode(&img),
            common::read_framecode(&one),
            "{t}"
        );
        assert_eq!(img.get(80, 70), one.get(80, 70), "{t}");
    }
    // The pass itself returns all 12 when asked directly (sorted).
    let mut sorted = times.clone();
    sorted.sort();
    let seq = cinecut_media::decode::extract_sequential(
        e.backend().unwrap(),
        &file,
        &sorted,
        160,
        90,
        &c,
    )
    .expect("one sequential pass");
    assert_eq!(seq.len(), 12);
    assert_eq!(
        common::read_framecode(&seq[0]),
        4,
        "first frame at or after 0.11 s"
    );
    // Picks closer than 0.1 s take one seek each and may share a frame.
    let close: Vec<cinecut_model::Time> = (0..10)
        .map(|i| cinecut_model::Time::from_millis(500 + 10 * i))
        .collect();
    let got =
        cinecut_media::decode::extract_frames(e.backend().unwrap(), &file, &close, 160, 90, &c);
    let codes: Vec<u32> = got
        .iter()
        .map(|r| common::read_framecode(r.as_ref().unwrap()))
        .collect();
    assert_eq!(codes, vec![15, 16, 16, 16, 17, 17, 17, 18, 18, 18]);
}

#[test]
fn otio_export_matches_the_timeline() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("otio");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
a = red | trim(0, 2s) | fade_in(0.5s)
b = blue | trim(1s, 3s) | speed(2)
timeline(a, dissolve(0.5s), b, gap(1s))
pip = place(blue | trim(0, 1s) | transform(scale=0.4), at=0.5s)
marker(1s, "beat")
"#,
    );
    let r = e.export(
        &cinecut_engine::ExportReq {
            kind: Some("otio".into()),
            out: Some("cut.otio".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok && r.text.contains("2 tracks, 1 markers"), "{}", r.text);
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("cut.otio")).unwrap()).unwrap();
    let v1 = doc["tracks"]["children"][0]["children"].as_array().unwrap();
    let frames: f64 = v1
        .iter()
        .filter(|k| k["OTIO_SCHEMA"] != "Transition.1")
        .map(|k| k["source_range"]["duration"]["value"].as_f64().unwrap())
        .sum();
    assert_eq!(frames, e.project().total_frames() as f64);
    assert_eq!(v1[1]["OTIO_SCHEMA"], "Transition.1");
    assert_eq!(v1[0]["metadata"]["cinecut"]["fade_in_s"], 0.5);
    assert_eq!(v1[2]["effects"][0]["OTIO_SCHEMA"], "LinearTimeWarp.1");
    let url = v1[0]["media_references"]["DEFAULT_MEDIA"]["target_url"]
        .as_str()
        .unwrap();
    assert!(
        url.starts_with("file://") && url.ends_with("/red.mp4"),
        "{url}"
    );
    assert_eq!(doc["tracks"]["markers"][0]["name"], "beat");
    // Only .otio is written for kind=otio.
    let r = e.export(
        &cinecut_engine::ExportReq {
            kind: Some("otio".into()),
            out: Some("cut.json".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(!r.ok && r.text.contains("otio"), "{}", r.text);
}

#[test]
fn edl_and_fcpxml_exports_hold_the_cut() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("edl");
    let mut e = engine(&dir);
    eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
a = red | trim(0, 2s)
b = blue | trim(1s, 3s)
timeline(a, dissolve(0.5s), b)
bed = music(blue | trim(0, 1s), at=1s)
marker(1s, "beat")
"#,
    );
    let export = |e: &mut Engine, kind: &str, out: &str| {
        let r = e.export(
            &cinecut_engine::ExportReq {
                kind: Some(kind.into()),
                out: Some(out.into()),
                from: None,
                to: None,
            },
            &CancelToken::new(),
        );
        assert!(r.ok, "{}", r.text);
        std::fs::read_to_string(dir.join(out)).unwrap()
    };
    let edl = export(&mut e, "edl", "cut.edl");
    let lines: Vec<&str> = edl.lines().filter(|l| l.starts_with('0')).collect();
    assert_eq!(
        lines,
        vec![
            "001  AX       B     C        00:00:00:00 00:00:01:15 01:00:00:00 01:00:01:15",
            "002  AX       B     C        00:00:01:15 00:00:01:15 01:00:01:15 01:00:01:15",
            "002  AX       B     D    015 00:00:01:00 00:00:03:00 01:00:01:15 01:00:03:15",
            "003  AX       A2    C        00:00:00:00 00:00:01:00 01:00:01:00 01:00:02:00",
        ],
        "{edl}"
    );
    let x = export(&mut e, "fcpxml", "cut.fcpxml");
    assert!(
        x.contains("<fcpxml version=\"1.10\">") && x.contains("duration=\"7/2s\""),
        "{x}"
    );
    assert!(
        x.contains("<transition name=\"Cross Dissolve\" offset=\"3/2s\" duration=\"1/2s\"/>"),
        "{x}"
    );
    assert!(
        x.contains("name=\"b\" offset=\"26/15s\" start=\"37/30s\""),
        "{x}"
    );
    assert!(x.contains("lane=\"-1\" name=\"bed\" offset=\"1s\""), "{x}");
    assert!(
        x.contains("<marker start=\"1s\" duration=\"1/30s\" value=\"beat\"/>"),
        "{x}"
    );
}

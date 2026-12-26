//! The preview part cache against real FFmpeg: a second preview of an unchanged timeline is
//! joined from cached parts, and after a local edit only the parts around it are rendered
//! again — with every frame where it belongs.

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
use serde_json::Value;
use std::path::Path;
use std::time::Instant;

fn preview(e: &mut Engine) -> (Value, f64) {
    let t = Instant::now();
    let r = e.export(
        &ExportReq {
            kind: Some("preview".into()),
            out: Some("preview.mp4".into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    (r.data, t.elapsed().as_secs_f64())
}

fn code(e: &Engine, file: &Path, k: i64) -> (&'static str, u32) {
    let t = Rate::fps(30).frames_to_time(k);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    (common::read_color(&img), common::read_framecode(&img))
}

#[test]
fn previews_reuse_the_parts_an_edit_did_not_touch() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("part-cache");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    // 24 half-second clips, alternating red and blue, each from its own source range (no two
    // parts are the same, so the first preview has nothing to reuse).
    let mut src = String::from(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n",
    );
    let mut names = Vec::new();
    for i in 0..24 {
        // Starts in tenths of a second: 0.0, 0.2, … 3.2, then 0.2, 0.6, … again per colour.
        let (asset, from) = (if i % 2 == 0 { "red" } else { "blue" }, (i * 2) % 34);
        src.push_str(&format!(
            "c{i} = {asset} | trim({}.{}s, {}.{}s)\n",
            from / 10,
            from % 10,
            (from + 5) / 10,
            (from + 5) % 10
        ));
        names.push(format!("c{i}"));
    }
    src.push_str(&format!("timeline({})\n", names.join(", ")));
    let r = e.eval(&src, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);

    let (first, t1) = preview(&mut e);
    let n = first["parts"].as_u64().unwrap();
    assert!(n >= 3, "content-defined parts: {first}");
    assert_eq!(first["reused"], serde_json::json!([0, 0]), "{first}");
    let (again, t2) = preview(&mut e);
    assert_eq!(again["parts"].as_u64().unwrap(), n);
    assert_eq!(
        again["reused"],
        serde_json::json!([n, n]),
        "nothing changed: {again}"
    );

    // A local edit: c12 becomes shorter. Only the parts around it are rendered again.
    let r = e.eval(
        "c12 = red | trim(2.5s, 2.8s)",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let (edited, t3) = preview(&mut e);
    let m = edited["parts"].as_u64().unwrap();
    let reused = edited["reused"][0].as_u64().unwrap();
    assert!(
        reused >= 1 && reused + 2 >= m,
        "pictures reused after a local edit: {edited}"
    );
    eprintln!(
        "parts {n}: first {t1:.2}s, unchanged {t2:.2}s, after an edit {t3:.2}s ({reused} of {m} pictures reused)"
    );
    // Every frame where it belongs: 23 clips of 15 frames and c12 of 9.
    let out = dir.join("preview.mp4");
    assert_eq!(edited["frames"], 23 * 15 + 9, "{edited}");
    // c12 starts at frame 180 (source 2.5 s = frame 75 of red), c13 at 189 (blue from 2.6 s).
    assert_eq!(code(&e, &out, 180), ("red", 75));
    assert_eq!(code(&e, &out, 189), ("blue", 78));
    // The last frame: c23 (blue from 1.2 s), its 15th frame.
    assert_eq!(code(&e, &out, 23 * 15 + 9 - 1), ("blue", 50));
}

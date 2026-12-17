//! Watching the timeline renders only what is looked at: sparse frames one by one, close
//! frames as one range, and the audio of the requested range — with timeline times shown.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, WatchReq};
use cinecut_media::CancelToken;
use serde_json::json;

#[test]
fn timeline_watch_renders_only_the_frames_it_shows() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("watch-range");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    // 12 clips of 3 s, alternating red and blue: 36 s.
    let mut src = String::from(
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n",
    );
    let mut names = Vec::new();
    for i in 0..12 {
        src.push_str(&format!(
            "c{i} = {} | trim(0.5s, 3.5s)\n",
            if i % 2 == 0 { "red" } else { "blue" }
        ));
        names.push(format!("c{i}"));
    }
    src.push_str(&format!("timeline({})", names.join(", ")));
    let r = e.eval(&src, &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);

    let watch = |e: &mut Engine, v: serde_json::Value| {
        let req: WatchReq = serde_json::from_value(v).unwrap();
        let r = e.watch(&req, &c);
        assert!(r.ok, "{}", r.text);
        r
    };
    // A sheet over the whole timeline: one frame per pick.
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "sheet", "n": 4}),
    );
    assert!(r.text.contains("rendered 4 single frames"), "{}", r.text);
    // Frames close together: one short range.
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "frames", "times": ["7s", "8s"]}),
    );
    assert!(
        r.text.contains("rendered a preview of 00:07.000-00:08.033"),
        "{}",
        r.text
    );
    let clips: Vec<&str> = r.data["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["clip"].as_str().unwrap())
        .collect();
    assert_eq!(clips, vec!["c2", "c2"], "{}", r.data);
    // Audio of a range, shown on the timeline clock.
    let r = watch(
        &mut e,
        json!({"target": "timeline", "mode": "audio", "from": "10s", "to": "12s"}),
    );
    assert!(r.text.contains("00:10.000-00:12.000"), "{}", r.text);
}

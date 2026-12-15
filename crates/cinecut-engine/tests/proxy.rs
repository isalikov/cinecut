//! Proxies against real FFmpeg: `inspect q=proxy` builds a proxy once; source frames in
//! `watch` read it and show the same source frames as the original; analysis of a source with
//! a proxy finds the same cuts; previews read proxies and say so, exports never do; heavy
//! sources without a proxy get a hint (lint and watch).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_core::Time;
use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir.to_path_buf())).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn inspect(e: &mut Engine, q: &str, id: Option<&str>) -> cinecut_engine::Reply {
    e.inspect(
        &InspectReq {
            q: Some(q.into()),
            id: id.map(String::from),
            ..Default::default()
        },
        &CancelToken::new(),
    )
}

fn eval(e: &mut Engine, code: &str) {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
}

fn export(e: &mut Engine, kind: &str, out: &str) -> String {
    let r = e.export(
        &ExportReq {
            kind: Some(kind.into()),
            out: Some(out.into()),
            from: None,
            to: None,
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

/// Frame codes `watch` shows of `target` at `times`.
fn watched_codes(e: &mut Engine, dir: &Path, target: &str, times: &[&str]) -> (Vec<u32>, String) {
    let r = e.watch(
        &WatchReq {
            target: target.into(),
            mode: Some("frames".into()),
            times: Some(times.iter().map(|t| json!(t)).collect()),
            size: Some(320),
            format: Some("png".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let codes = r
        .images
        .iter()
        .enumerate()
        .map(|(i, img)| {
            let png = dir.join(format!("w{i}.png"));
            std::fs::write(&png, &img.data).unwrap();
            let f = extract_frame(
                e.backend().unwrap(),
                &png,
                Time::ZERO,
                img.width,
                img.height,
                &CancelToken::new(),
            )
            .unwrap();
            common::read_framecode(&f)
        })
        .collect();
    (codes, r.text)
}

#[test]
fn proxies_stand_in_for_sources_when_looking_and_previewing() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("proxy");
    let mut e = engine(&dir);
    eval(
        &mut e,
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\ncuts = load(\"shots.mp4\")\ntimeline(red | trim(0, 1s), blue | trim(0, 1s))",
    );
    let (before, _) = watched_codes(&mut e, &dir, "red", &["0.5s", "1s", "2s"]);
    assert_eq!(before, vec![15, 30, 60]);

    let r = inspect(&mut e, "proxy", Some("red"));
    assert!(
        r.ok && r.text.contains("proxy of 'red' built"),
        "{}",
        r.text
    );
    assert!(
        inspect(&mut e, "proxy", Some("red"))
            .text
            .contains("exists")
    );
    let (after, text) = watched_codes(&mut e, &dir, "red", &["0.5s", "1s", "2s"]);
    assert_eq!(
        after, before,
        "the proxy shows the same source frames: {text}"
    );

    // Previews read the proxy (red), exports the originals.
    let t = export(&mut e, "preview", "p.mp4");
    assert!(t.contains("from proxies (1 inputs)"), "{t}");
    let f = extract_frame(
        e.backend().unwrap(),
        &dir.join("p.mp4"),
        Time::from_millis(500),
        320,
        180,
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        (common::read_color(&f), common::read_framecode(&f)),
        ("red", 15)
    );
    let t = export(&mut e, "final", "f.mp4");
    assert!(!t.contains("proxies"), "{t}");

    // Analysis of a source with a proxy finds the cuts at 2 s, 3 s and 5 s.
    assert!(inspect(&mut e, "proxy", Some("cuts")).ok);
    let r = e.inspect(
        &InspectReq {
            q: Some("asset".into()),
            id: Some("cuts".into()),
            analyze: true,
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok && r.text.contains("from its proxy"), "{}", r.text);
    for cut in ["00:02.000", "00:03.000", "00:05.000"] {
        assert!(r.text.contains(cut), "cut at {cut}: {}", r.text);
    }

    // A heavy source: a hint until it has a proxy.
    let o = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("testsrc2=s=2560x1440:r=30:d=1")
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(dir.join("big.mp4"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    eval(&mut e, "big = load(\"big.mp4\")\nappend(big)");
    assert!(inspect(&mut e, "lint", None).text.contains("HEAVY_SOURCE"));
    let (_, text) = watched_codes(&mut e, &dir, "big", &["0.5s"]);
    assert!(text.contains("inspect q=proxy id=big"), "{text}");
    assert!(
        inspect(&mut e, "proxy", Some("big"))
            .text
            .contains("2560x1440 -> 1280x720")
    );
    assert!(!inspect(&mut e, "lint", None).text.contains("HEAVY_SOURCE"));
}

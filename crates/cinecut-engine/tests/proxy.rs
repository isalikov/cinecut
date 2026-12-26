//! Proxies against real FFmpeg: `inspect q=proxy` builds a proxy once; source frames in
//! `watch` read it and show the same source frames as the original; analysis of a source with
//! a proxy finds the same cuts; previews read proxies and say so, exports never do; heavy
//! sources without a proxy get a hint (lint and watch).

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Time;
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

/// RGB at (x, y) of frame `k` of a 320x180 file.
fn rgb_at(e: &Engine, file: &Path, k: i64, x: u32, y: u32) -> [u8; 3] {
    let t = cinecut_model::Rate::fps(30).frames_to_time(k);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    img.get(x, y)
}

fn near(got: [u8; 3], want: [u8; 3], what: &str) {
    let ok = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 40);
    assert!(ok, "{what}: got {got:?}, want {want:?} ±40");
}

#[test]
fn cropped_overlays_show_the_same_region_from_a_proxy() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("proxy-crop");
    // Above 1080p (its proxy is 1280x720): the left half red, the right half blue.
    let o = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg("color=c=red:s=1280x1440:r=30:d=1")
        .args(["-f", "lavfi", "-i", "color=c=blue:s=1280x1440:r=30:d=1"])
        .args([
            "-filter_complex",
            "[0][1]hstack",
            "-c:v",
            "libx264",
            "-preset",
        ])
        .args(["ultrafast", "-pix_fmt", "yuv420p"])
        .arg(dir.join("halves.mp4"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    // Over the black gap of V1, scale 1 fills the frame's height: 180 px high, centred.
    let cases = [
        // The right 40 %: blue only, 128 px wide at x 96..224.
        (
            "(0.6, 0, 0, 0)",
            vec![(110, [0, 0, 255]), (210, [0, 0, 255])],
        ),
        // The middle 20 % (both sides cut): red, then blue, 64 px wide at x 128..192.
        (
            "(0.4, 0, 0.4, 0)",
            vec![(140, [255, 0, 0]), (180, [0, 0, 255])],
        ),
    ];
    for (crop, want) in cases {
        let script = format!(
            "project(fps=30, size=(320,180))\nu = load(\"halves.mp4\")\ntimeline(gap(1s))\nover = place(u | trim(0, 1s) | transform(crop={crop}), track=\"V2\")"
        );
        let mut e = engine(&dir);
        eval(&mut e, &script);
        let t = export(&mut e, "preview", "original.mp4");
        assert!(!t.contains("from proxies"), "{t}");
        assert!(inspect(&mut e, "proxy", Some("u")).ok);
        let t = export(&mut e, "preview", "proxy.mp4");
        assert!(t.contains("from proxies (1 inputs)"), "{t}");
        for (x, rgb) in want {
            for file in ["original.mp4", "proxy.mp4"] {
                let got = rgb_at(&e, &dir.join(file), 15, x, 90);
                near(got, rgb, &format!("crop={crop}, {file}, x={x}"));
            }
        }
        let (a, b) = (
            rgb_at(&e, &dir.join("original.mp4"), 15, 60, 90),
            rgb_at(&e, &dir.join("proxy.mp4"), 15, 60, 90),
        );
        near(a, [0, 0, 0], "black outside the overlay");
        near(b, [0, 0, 0], "black outside the overlay, from the proxy");
        let _ = std::fs::remove_dir_all(dir.join(".cache"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

//! Colour against real FFmpeg: renders are tagged BT.709; a source with non-square pixels
//! (720x576 at 64:45) fills a 1024x576 frame instead of being letterboxed; a BT.601 source is
//! converted to the BT.709 matrix; HDR sources (PQ and HLG, BT.2020) are tone-mapped where
//! FFmpeg has zscale and rejected with HDR_UNSUPPORTED where it has not.
//!
//! Expected values were measured on FFmpeg 6.1 and 9.0 (centre pixels, RGB):
//! - BT.601 green (0, 192, 0): (0, 190..192, 0) converted, (0, 160..162, 0) when the BT.601
//!   values are passed through as BT.709;
//! - PQ red at 100 nits: (152, 0, 0) tone-mapped, (118, 71, 46) untouched (BT.2020 primaries
//!   read as BT.709);
//! - PQ white at 203 nits (the HDR reference white of ITU-R BT.2408): 201 tone-mapped, 148
//!   untouched;
//! - HLG red: (157, 0, 0) tone-mapped, (138, 56, 33) untouched.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use cinecut_perception::Image;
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

fn ffmpeg(args: &[&str], out: &Path) {
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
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

/// Frame `n` (at 25 fps) of a rendered file, at its full size.
fn frame(e: &Engine, path: &Path, n: i64, w: u32, h: u32) -> Image {
    extract_frame(
        e.backend().unwrap(),
        path,
        Rate::fps(25).frames_to_time(n),
        w,
        h,
        &CancelToken::new(),
    )
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> cinecut_engine::Reply {
    e.eval(code, &EvalOpts::default(), &CancelToken::new())
}

/// The centre pixel of the frame `watch` shows of `target` at `t` (PNG, 320 px wide).
fn watched(e: &mut Engine, dir: &Path, target: &str, t: &str, x: u32, y: u32) -> [u8; 3] {
    let r = e.watch(
        &WatchReq {
            target: target.into(),
            mode: Some("frames".into()),
            times: Some(vec![json!(t)]),
            size: Some(320),
            format: Some("png".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    let img = &r.images[0];
    let png = dir.join(format!("watched_{target}.png"));
    std::fs::write(&png, &img.data).unwrap();
    extract_frame(
        e.backend().unwrap(),
        &png,
        cinecut_model::Time::ZERO,
        img.width,
        img.height,
        &CancelToken::new(),
    )
    .unwrap()
    .get(x, y)
}

#[test]
fn renders_are_bt709_and_honour_pixel_aspect_and_matrix() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("color");
    // 720x576 storage pixels at 64:45 (PAL 16:9): 1024x576 on screen.
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=720x576:r=25:d=1,setsar=64/45",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ],
        &dir.join("ana.mp4"),
    );
    let mut e = engine(&dir);
    let r = eval(
        &mut e,
        "project(fps=25, size=(1024,576))\nana = load(\"ana.mp4\")\ntimeline(ana)",
    );
    assert!(r.ok, "{}", r.text);
    let v = e.project().assets["ana"].media.video.clone().unwrap();
    assert_eq!((v.display_width, v.display_height), (1024, 576));
    assert!(!r.text.contains("LETTERBOX"), "{}", r.text);
    export(&mut e, "ana_out.mp4");
    let out = dir.join("ana_out.mp4");
    let img = frame(&e, &out, 5, 1024, 576);
    for x in [4, 512, 1019] {
        let [r, g, b] = img.get(x, 288);
        assert!(
            r > 200 && g < 60 && b < 60,
            "x={x}: {:?} (not letterboxed)",
            [r, g, b]
        );
    }
    let probe =
        cinecut_media::probe::probe(e.backend().unwrap(), &out, &CancelToken::new()).unwrap();
    let ov = probe.video.unwrap();
    assert_eq!(
        (
            ov.color_space.as_deref(),
            ov.color_primaries.as_deref(),
            ov.color_transfer.as_deref(),
            ov.color_range.as_deref()
        ),
        (Some("bt709"), Some("bt709"), Some("bt709"), Some("tv")),
        "renders are tagged BT.709"
    );

    // A BT.601 (smpte170m) source: green (0, 192, 0) encoded with the BT.601 matrix.
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0x00C000:s=320x180:r=25:d=1,scale=out_color_matrix=bt601:out_range=tv,format=yuv420p",
            "-c:v",
            "libx264",
            "-crf",
            "0",
            "-colorspace",
            "smpte170m",
            "-color_primaries",
            "smpte170m",
            "-color_trc",
            "smpte170m",
        ],
        &dir.join("sd.mp4"),
    );
    // With a title (magenta text on a magenta box) over the lower part of the frame.
    let r = eval(
        &mut e,
        "project(size=(640,360))\nsd = load(\"sd.mp4\")\ntimeline(sd)\ncard = title(\"TITLE\", at=0s, dur=1s, pos=(0.5, 0.8), size=0.2, color=\"#ff00ff\", bg=\"#ff00ff\")",
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "sd_out.mp4");
    let img = frame(&e, &dir.join("sd_out.mp4"), 5, 640, 360);
    let [r, g, b] = img.get(320, 100);
    assert!(
        (180..=200).contains(&g) && r < 20 && b < 20,
        "BT.601 green converted to BT.709: {:?} (passed through it reads about 160)",
        [r, g, b]
    );
    let [r, g, b] = img.get(320, 288);
    assert!(
        r > 235 && g < 20 && b > 235,
        "title colour: {:?}",
        [r, g, b]
    );

    // Full range (pc): green (0, 192, 0) | dark grey (16, 16, 16), BT.709.
    ffmpeg(
        &[
            "-filter_complex",
            "color=c=0x00C000:s=160x180:r=25:d=1[a];color=c=0x101010:s=160x180:r=25:d=1[b];[a][b]hstack,scale=out_color_matrix=bt709:out_range=pc,format=yuv420p",
            "-c:v",
            "libx264",
            "-crf",
            "0",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "pc",
        ],
        &dir.join("full.mp4"),
    );
    let r = eval(
        &mut e,
        "project(size=(320,180))\nremove_title()\nfull = load(\"full.mp4\")\ntimeline(full)",
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "full_out.mp4");
    let img = frame(&e, &dir.join("full_out.mp4"), 5, 320, 180);
    let [r, g, b] = img.get(80, 90);
    assert!(
        (185..=200).contains(&g) && r < 20 && b < 20,
        "full-range green: {:?} (unconverted on FFmpeg 9 it reads 203)",
        [r, g, b]
    );
    let grey = img.get(240, 90);
    assert!(
        grey.iter().all(|c| (10..=22).contains(c)),
        "full-range dark grey: {grey:?} (unconverted on FFmpeg 9 it reads 0)"
    );
    // `watch` shows sources as renders convert them.
    let [r, g, b] = watched(&mut e, &dir, "full", "0.2s", 80, 90);
    assert!(
        (185..=200).contains(&g) && r < 20 && b < 20,
        "watched: {:?}",
        [r, g, b]
    );
    let [r, g, b] = watched(&mut e, &dir, "sd", "0.2s", 160, 60);
    assert!(
        (180..=200).contains(&g) && r < 20 && b < 20,
        "watched: {:?}",
        [r, g, b]
    );

    // Untagged HD is taken as BT.709 (FFmpeg alone reads it as BT.601: about (11, 224, 2)).
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0x00C000:s=1280x720:r=25:d=1,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=colorspace=unknown:color_primaries=unknown:color_trc=unknown",
            "-c:v",
            "libx264",
            "-crf",
            "0",
        ],
        &dir.join("hd.mp4"),
    );
    let r = eval(&mut e, "hd = load(\"hd.mp4\")\ntimeline(hd)");
    assert!(r.ok, "{}", r.text);
    assert_eq!(
        e.project().assets["hd"]
            .media
            .video
            .as_ref()
            .unwrap()
            .color_space,
        None
    );
    export(&mut e, "hd_out.mp4");
    let [r, g, b] = frame(&e, &dir.join("hd_out.mp4"), 5, 320, 180).get(160, 90);
    assert!(
        (185..=200).contains(&g) && r < 20 && b < 20,
        "rendered: {:?}",
        [r, g, b]
    );
    let [r, g, b] = watched(&mut e, &dir, "hd", "0.2s", 160, 90);
    assert!(
        (185..=200).contains(&g) && r < 20 && b < 20,
        "watched: {:?}",
        [r, g, b]
    );
}

#[test]
fn hdr_is_tone_mapped_or_rejected() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("hdr");
    let mut e = engine(&dir);
    let tonemap = e.backend().unwrap().caps.tonemap;
    if std::env::var("CINECUT_EXPECT_TONEMAP").is_ok_and(|v| v == "1") {
        assert!(
            tonemap,
            "CINECUT_EXPECT_TONEMAP=1 but FFmpeg lacks zscale or tonemap"
        );
    }
    // PQ: red at 100 nits | white at 203 nits. HLG: red. 10-bit HEVC, BT.2020.
    let x265 =
        |trc: &str| format!("log-level=error:colorprim=bt2020:transfer={trc}:colormatrix=bt2020nc");
    let to_hdr = |trc: &str, nits: u32| {
        if tonemap {
            format!(
                "format=gbrpf32le,zscale=tin=bt709:pin=bt709:min=bt709:t={trc}:p=bt2020:m=bt2020nc:npl={nits},format=yuv420p10le"
            )
        } else {
            // Without zscale only the tags matter: the render is refused.
            "format=yuv420p10le".to_string()
        }
    };
    let pq_graph = format!(
        "color=c=red:s=160x180:r=25:d=1,{}[l];color=c=white:s=160x180:r=25:d=1,{}[r];[l][r]hstack",
        to_hdr("smpte2084", 100),
        to_hdr("smpte2084", 203)
    );
    let pq_params = x265("smpte2084");
    ffmpeg(
        &[
            "-filter_complex",
            &pq_graph,
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            &pq_params,
        ],
        &dir.join("pq.mp4"),
    );
    let hlg_graph = format!(
        "color=c=red:s=320x180:r=25:d=1,{}",
        to_hdr("arib-std-b67", 100)
    );
    let hlg_params = x265("arib-std-b67");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            &hlg_graph,
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            &hlg_params,
        ],
        &dir.join("hlg.mp4"),
    );
    let r = eval(
        &mut e,
        "project(fps=25, size=(320,180))\npq = load(\"pq.mp4\")\nhlg = load(\"hlg.mp4\")\ntimeline(pq, hlg)",
    );
    if !tonemap {
        assert!(
            !r.ok && r.text.contains("HDR_UNSUPPORTED") && r.text.contains("libzimg"),
            "{}",
            r.text
        );
        return;
    }
    assert!(r.ok, "{}", r.text);
    let lint = e
        .inspect(
            &InspectReq {
                q: Some("lint".into()),
                ..Default::default()
            },
            &CancelToken::new(),
        )
        .text;
    assert!(
        lint.matches("HDR_TONEMAPPED").count() == 2 && !lint.contains("HDR_UNSUPPORTED"),
        "{lint}"
    );
    export(&mut e, "hdr_out.mp4");
    let out = dir.join("hdr_out.mp4");
    let pq = frame(&e, &out, 5, 320, 180);
    let [r, g, b] = pq.get(80, 90);
    assert!(
        r > 120 && g < 30 && b < 30,
        "PQ red: {:?} (untouched about (118, 71, 46))",
        [r, g, b]
    );
    let [r, g, b] = pq.get(240, 90);
    assert!(
        r > 180 && g > 180 && b > 180,
        "PQ reference white: {:?} (untouched about 148)",
        [r, g, b]
    );
    let [r, g, b] = frame(&e, &out, 30, 320, 180).get(160, 90);
    assert!(
        r > 120 && g < 30 && b < 30,
        "HLG red: {:?} (untouched about (138, 56, 33))",
        [r, g, b]
    );
    // `watch` shows the sources tone-mapped too.
    let [r, g, b] = watched(&mut e, &dir, "pq", "0.2s", 80, 90);
    assert!(
        r > 120 && g < 30 && b < 30,
        "watched PQ red: {:?}",
        [r, g, b]
    );
    let [r, g, b] = watched(&mut e, &dir, "hlg", "0.2s", 160, 90);
    assert!(
        r > 120 && g < 30 && b < 30,
        "HLG red: {:?} (untouched about (138, 56, 33))",
        [r, g, b]
    );

    // An HDR overlay: the HLG red as a half-size picture over the PQ white.
    let r = eval(
        &mut e,
        "pip = place(hlg | transform(scale=0.5, pos=(0.75, 0.5)), at=0s)",
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "hdr_pip.mp4");
    let img = frame(&e, &dir.join("hdr_pip.mp4"), 5, 320, 180);
    let [r, g, b] = img.get(240, 90);
    assert!(r > 120 && g < 30 && b < 30, "HLG overlay: {:?}", [r, g, b]);
    let [r, g, b] = img.get(240, 20);
    assert!(
        r > 180 && g > 180 && b > 180,
        "PQ white around it: {:?}",
        [r, g, b]
    );
}

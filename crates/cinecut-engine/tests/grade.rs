//! Colour grading against real FFmpeg: each grade control and a `.cube` LUT (a red/blue swap,
//! full and half mix) on V1 clips, an overlay graded on its own, and a grade of the whole
//! frame, read back as pixels and compared with Cinecut's own arithmetic
//! (`perception::look::look_rgb`) applied to the ungraded render; a missing or changed LUT is a
//! lint error.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use cinecut_model::look::Grade;
use cinecut_perception::look::{Cube, look_rgb, parse_cube};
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

fn eval(e: &mut Engine, code: &str) -> cinecut_engine::Reply {
    e.eval(code, &EvalOpts::default(), &CancelToken::new())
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

/// The pixel at (x, y) of the frame at `secs` of a 320x180 render.
fn pixel(e: &Engine, file: &Path, secs: f64, x: u32, y: u32) -> [f64; 3] {
    let t = Rate::fps(25).frames_to_time((secs * 25.0).round() as i64);
    let img = extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap();
    img.get(x, y).map(|v| v as f64 / 255.0)
}

fn expect(got: [f64; 3], want: [f64; 3], what: &str) {
    let ok = got
        .iter()
        .zip(want)
        .all(|(g, w)| (g - w).abs() * 255.0 <= 4.0);
    assert!(
        ok,
        "{what}: got {:?}, want {:?}",
        got.map(|v| (v * 255.0).round()),
        want.map(|v| (v * 255.0).round())
    );
}

fn swap_cube() -> String {
    let mut s = String::from("TITLE \"swap\"\nLUT_3D_SIZE 17\n");
    for b in 0..17 {
        for g in 0..17 {
            for r in 0..17 {
                s.push_str(&format!(
                    "{} {} {}\n",
                    b as f64 / 16.0,
                    g as f64 / 16.0,
                    r as f64 / 16.0
                ));
            }
        }
    }
    s
}

#[test]
fn grades_and_luts_change_pixels_as_computed() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("grade");
    // A BT.709 source of (192, 96, 64).
    let o = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg("color=c=0xC06040:s=320x180:r=25:d=3,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p")
        .args(["-c:v", "libx264", "-crf", "0", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"])
        .arg(dir.join("warm.mp4"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(dir.join("swap.cube"), swap_cube()).unwrap();
    let swap: Cube = parse_cube(&swap_cube()).unwrap();

    let mut e = engine(&dir);
    let r = eval(
        &mut e,
        r#"project(fps=25, size=(320,180))
w = load("warm.mp4")
plain = w | trim(0, 0.4s)
bright = w | trim(0, 0.4s) | grade(exposure=1)
punchy = w | trim(0, 0.4s) | grade(contrast=1.5)
grey = w | trim(0, 0.4s) | grade(saturation=0)
warmer = w | trim(0, 0.4s) | grade(temp=0.8)
swapped = w | trim(0, 0.4s) | lut("swap.cube")
half = w | trim(0, 0.4s) | grade(saturation=0.5) | lut("swap.cube", mix=0.5)
timeline(plain, bright, punchy, grey, warmer, swapped, half)
pip = place(w | trim(0, 2.8s) | transform(scale=0.25, pos=(0.85, 0.2)) | grade(saturation=0), at=0s)"#,
    );
    assert!(r.ok, "{}", r.text);
    export(&mut e, "graded.mp4");
    let out = dir.join("graded.mp4");
    let base = pixel(&e, &out, 0.2, 100, 120);
    let g = |f: fn(&mut Grade)| {
        let mut x = Grade::default();
        f(&mut x);
        x
    };
    for (i, (what, grade, lut)) in [
        ("exposure=1", g(|x| x.exposure = 1.0), None),
        ("contrast=1.5", g(|x| x.contrast = 1.5), None),
        ("saturation=0", g(|x| x.saturation = 0.0), None),
        ("temp=0.8", g(|x| x.temp = 0.8), None),
        ("swap LUT", Grade::default(), Some((&swap, 1.0))),
        (
            "saturation=0.5 + half swap",
            g(|x| x.saturation = 0.5),
            Some((&swap, 0.5)),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let got = pixel(&e, &out, 0.4 * (i + 1) as f64 + 0.2, 100, 120);
        expect(got, look_rgb(&grade, lut, base), what);
    }
    // The picture in picture is grey, the frame around it keeps its colour.
    let pip = pixel(&e, &out, 0.2, 272, 36);
    expect(
        pip,
        look_rgb(&g(|x| x.saturation = 0.0), None, base),
        "graded overlay",
    );

    // A grade of the whole frame: every clip and the overlay, darker by a stop.
    let r = eval(&mut e, "grade(exposure=-1)");
    assert!(r.ok, "{}", r.text);
    export(&mut e, "frame.mp4");
    let out = dir.join("frame.mp4");
    let dark = g(|x| x.exposure = -1.0);
    expect(
        pixel(&e, &out, 0.2, 100, 120),
        look_rgb(&dark, None, base),
        "frame grade",
    );
    expect(
        pixel(&e, &out, 0.2, 272, 36),
        look_rgb(
            &dark,
            None,
            look_rgb(&g(|x| x.saturation = 0.0), None, base),
        ),
        "frame grade over the graded overlay",
    );

    // The LUT file changed, then went missing: errors until lut() is run again.
    std::fs::write(
        dir.join("swap.cube"),
        swap_cube().replace("TITLE \"swap\"", "TITLE \"other\""),
    )
    .unwrap();
    let lint = |e: &mut Engine| {
        e.inspect(
            &InspectReq {
                q: Some("lint".into()),
                ..Default::default()
            },
            &CancelToken::new(),
        )
        .text
    };
    assert!(lint(&mut e).contains("LUT_CHANGED"), "{}", lint(&mut e));
    std::fs::remove_file(dir.join("swap.cube")).unwrap();
    assert!(lint(&mut e).contains("MISSING_LUT"), "{}", lint(&mut e));
    assert!(
        !eval(&mut e, "x = 1s").ok,
        "a missing LUT blocks strict evaluation"
    );
}

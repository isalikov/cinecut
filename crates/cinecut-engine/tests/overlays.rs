//! Overlay video tracks against real FFmpeg: a placed clip shows the planned source frames
//! from its first timeline frame to its last (read back through the frame code), its sound is
//! mixed unless muted, a picture in picture lands where its transform puts it with the
//! planned opacity and alpha fade (also in a range that starts inside the fade), V3 draws over
//! V2, crop removes what it should, lint flags pictures outside the frame and overlapping
//! items, and overlays persist.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::decode::extract_frame;
use cinecut_model::Rate;
use cinecut_perception::Image;
use serde_json::json;
use std::path::Path;

fn engine(dir: &Path, project: Option<&str>) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: project.map(|p| dir.join(p)),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) -> String {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn export(e: &mut Engine, out: &str, range: Option<(&str, &str)>) {
    let r = e.export(
        &ExportReq {
            kind: Some("final".into()),
            out: Some(out.into()),
            from: range.map(|r| json!(r.0)),
            to: range.map(|r| json!(r.1)),
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
}

/// Output frame k at full size (320x180).
fn frame(e: &Engine, file: &Path, k: i64) -> Image {
    let t = Rate::fps(30).frames_to_time(k);
    extract_frame(e.backend().unwrap(), file, t, 320, 180, &CancelToken::new()).unwrap()
}

fn near(got: [u8; 3], want: [u8; 3], tol: u8, what: &str) {
    let ok = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= tol);
    assert!(ok, "{what}: got {got:?}, want {want:?} ±{tol}");
}

/// Levels (dBFS) of the 440 Hz (red) and 880 Hz (blue) tones in `[from, from+dur)` s.
fn tones(file: &Path, from: f64, dur: f64) -> (f64, f64) {
    let s = common::decode_audio(file, from, dur);
    (
        common::tone_db(&s, 48_000, 440.0),
        common::tone_db(&s, 48_000, 880.0),
    )
}

const RED: [u8; 3] = [254, 0, 0];
const BLUE: [u8; 3] = [0, 0, 254];

#[test]
fn overlays_show_planned_frames_where_their_transform_puts_them() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("overlays");
    let mut e = engine(&dir, Some("overlays.cinecut"));

    // 1. A full-frame cutaway on V2: timeline frames 15..30 show blue source frames 30..45,
    //    with blue's 880 Hz tone mixed over red's 440 Hz.
    let text = eval(
        &mut e,
        r#"
project(fps=30, size=(320,180))
red = load("red.mp4")
blue = load("blue.mp4")
timeline(red | trim(0, 2s))
cut = place(blue | trim(1s, 1.5s), at=0.5s)
"#,
    );
    assert!(text.contains("V1: 1 clip; V2: 1 clip"), "{text}");
    assert!(text.contains("V2: cut[00:00.500+15f full frame]"), "{text}");
    assert!(text.contains("lint: clean"), "{text}");
    export(&mut e, "cutaway.mp4", None);
    let out = dir.join("cutaway.mp4");
    for (k, color, code) in [
        (14, "red", 14),
        (15, "blue", 30),
        (22, "blue", 37),
        (29, "blue", 44),
        (30, "red", 30),
    ] {
        let img = frame(&e, &out, k);
        assert_eq!(
            (common::read_color(&img), common::read_framecode(&img)),
            (color, code),
            "output frame {k}"
        );
    }
    let (a, b) = tones(&out, 0.6, 0.3);
    assert!(
        (a + 18.1).abs() < 1.5 && (b + 18.1).abs() < 1.5,
        "both tones at full level under the cutaway: 440 Hz {a:.1} dB, 880 Hz {b:.1} dB"
    );
    let (a, b) = tones(&out, 1.6, 0.3);
    assert!(
        (a + 18.1).abs() < 1.5 && b < -50.0,
        "after it: 440 Hz {a:.1} dB, 880 Hz {b:.1} dB"
    );

    // 2. Picture in picture: half size in the lower right (x 160..320, y 90..180), half
    //    transparent, fading in over 6 frames, muted. Its solid lower half lies over V1's red.
    let text = eval(
        &mut e,
        "cut = place(blue | trim(1s, 1.5s) | transform(scale=0.5, pos=(0.75, 0.75), opacity=0.5) | fade_in(0.2s) | mute, at=0.5s)",
    );
    assert!(
        text.contains("V2: cut[00:00.500+15f 50%, (0.75, 0.75), opacity 50%, mute, fade_in 0.2s]"),
        "{text}"
    );
    export(&mut e, "pip.mp4", None);
    let out = dir.join("pip.mp4");
    let px = |k| frame(&e, &out, k).get(240, 160);
    near(px(14), RED, 12, "before the overlay");
    near(px(15), RED, 12, "first fade frame (alpha 0)");
    near(px(18), [191, 0, 64], 16, "fade half way (alpha 0.25)");
    near(px(21), [127, 0, 127], 16, "half transparent");
    near(px(29), [127, 0, 127], 16, "last frame");
    near(px(30), RED, 12, "after the overlay");
    let img = frame(&e, &out, 22);
    near(img.get(80, 160), RED, 12, "outside the picture");
    assert_eq!(
        common::read_framecode(&img),
        22,
        "V1 shows through around it"
    );
    let (_, b) = tones(&out, 0.6, 0.3);
    assert!(b < -50.0, "muted overlay: 880 Hz {b:.1} dB");

    // The preview labels frames with the overlays drawn over them.
    let r = e.watch(
        &WatchReq {
            target: "timeline".into(),
            mode: Some("frames".into()),
            times: Some(vec![json!("0.7s")]),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    assert!(r.text.contains("+cut"), "{}", r.text);

    // A range starting inside the fade continues it: output frame 0 is timeline frame 18.
    export(&mut e, "range.mp4", Some(("0.6s", "1.5s")));
    let range = dir.join("range.mp4");
    near(
        frame(&e, &range, 0).get(240, 160),
        [191, 0, 64],
        16,
        "range: fade half way",
    );
    near(
        frame(&e, &range, 3).get(240, 160),
        [127, 0, 127],
        16,
        "range: half transparent",
    );

    // 3. Track order and crop: V2 shows blue over the whole frame; V3 shows the solid lower
    //    half of red (crop removes its frame-code half), half size, at the top left
    //    (x 0..160, y 22..68), drawn over V2.
    eval(
        &mut e,
        r#"
remove(cut)
under = place(blue | trim(0, 1s), at=0s)
over = place(red | trim(0, 1s) | transform(scale=0.5, pos=(0.25, 0.25), crop=(0, 0.5, 0, 0)), track="V3")
"#,
    );
    export(&mut e, "tracks.mp4", Some(("0s", "1s")));
    let img = frame(&e, &dir.join("tracks.mp4"), 10);
    near(img.get(80, 26), RED, 16, "V3 over V2, cropped to solid red");
    near(img.get(80, 64), RED, 16, "V3 over V2, cropped to solid red");
    near(img.get(240, 160), BLUE, 16, "V2 elsewhere");
    near(img.get(80, 140), BLUE, 16, "below V3's picture");

    // 4. Lint: a picture leaving the frame warns; overlapping items on a track are rejected.
    let text = eval(
        &mut e,
        "edge = place(red | trim(0, 1s) | transform(scale=0.5, pos=(1, 0.5)), track=\"V4\")",
    );
    assert!(text.contains("WARN OVERLAY_OUTSIDE_FRAME edge"), "{text}");
    let r = e.eval(
        "clash = place(blue | trim(0, 1s), at=0.5s)",
        &EvalOpts::default(),
        &CancelToken::new(),
    );
    assert!(
        !r.ok && r.text.contains("VIDEO_OVERLAP") && r.text.contains("rolled back"),
        "{}",
        r.text
    );

    // 5. Overlays persist in the project file.
    let project = e.project().clone();
    drop(e);
    let text = std::fs::read_to_string(dir.join("overlays.cinecut")).unwrap();
    assert!(
        text.contains("\"V3\"") && text.contains("\"transform\"") && text.contains("\"crop\""),
        "{text}"
    );
    assert_eq!(
        engine(&dir, Some("overlays.cinecut")).project().timeline,
        project.timeline
    );
}

/// At 59.94 fps no frame starts on a whole microsecond. Cutaways and a title that cover their
/// clips exactly must do so on every frame: one frame of the picture below is a flash.
#[test]
fn items_cover_exactly_their_frames_at_59_94_fps() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("overlay_edges");
    let mut e = engine(&dir, None);
    let ranges = [
        "0.53, 1.07",
        "0, 0.4",
        "0.11, 0.74",
        "0.2, 0.61",
        "0.93, 1.6",
    ];
    let mut code = String::from(
        "project(fps=59.94, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n",
    );
    for (i, r) in ranges.iter().enumerate() {
        code.push_str(&format!("r{i} = red | trim({r})\n"));
    }
    code.push_str("timeline(r0, r1, r2, r3, r4)\n");
    for (i, r) in ranges.iter().enumerate().filter(|(i, _)| *i != 3) {
        code.push_str(&format!(
            "b{i} = place(blue | trim({r}) | mute, at=start(r{i}))\n"
        ));
    }
    code.push_str(
        "t = title(\"IIII\", at=start(r3), dur=0.41s, pos=(0.5, 0.75), size=0.2, bg=\"#0000ff\", color=\"#0000ff\")\n",
    );
    eval(&mut e, &code);
    export(&mut e, "edges.mp4", None);
    let out = dir.join("edges.mp4");
    let fps = Rate::new(60_000, 1001).unwrap();
    let picture = |k: i64| {
        extract_frame(
            e.backend().unwrap(),
            &out,
            fps.frames_to_time(k),
            320,
            180,
            &CancelToken::new(),
        )
        .unwrap()
        .get(160, 135)
    };
    for (i, s) in cinecut_model::plan::plan(e.project(), None)
        .unwrap()
        .segments
        .iter()
        .enumerate()
    {
        for k in [s.timeline_start, s.timeline_start + s.frames - 1] {
            near(picture(k), BLUE, 24, &format!("clip {i}, frame {k}"));
        }
    }
}

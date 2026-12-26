//! Drawn sources in the engine: they are not footage. Nothing opens, lists, analyzes or proxies
//! them as a file; `inspect` shows what draws them; lint checks the files drawings and effects
//! name (missing: error; changed: warning for images and fonts, error for LUTs).
//!
//! No FFmpeg: the project is written as a file and opened, and fingerprints are read directly.

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, InspectReq, Reply, WatchReq};
use cinecut_media::CancelToken;
use cinecut_media::probe::fingerprint;
use cinecut_model::Project;
use cinecut_model::effect::{Drawing, DrawingSource, EffectDef, EffectUse};
use cinecut_model::fx::{FxValue, ImageFile, LutFile};
use cinecut_model::project::{Asset, Clip, Item, MediaInfo, VideoInfo};
use cinecut_model::text::FontFile;
use cinecut_model::time::{Rate, Time};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn workdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cinecut-drawings-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("a work folder");
    d.canonicalize().expect("a canonical work folder")
}

fn write(path: &Path, bytes: &[u8]) -> String {
    std::fs::write(path, bytes).expect("a file");
    fingerprint(path).expect("a fingerprint")
}

/// A film over files in `dir`: V1 `shot` (footage with effect `vf`, whose definition names a
/// LUT and a font), then `card` (drawing `d1`, whose template names an image); V2 `logo` (the
/// same drawing). The footage is any file: nothing here decodes it.
fn film(dir: &Path) -> Project {
    let mut p = Project::new("drawings");
    p.settings.width = 320;
    p.settings.height = 180;
    p.settings.fps = Rate::fps(30);
    let path = dir.join("shot.mp4");
    let fp = write(&path, b"not really a film");
    p.assets.insert(
        "shot".into(),
        Asset {
            id: "shot".into(),
            path: path.to_string_lossy().into_owned(),
            fingerprint: fp,
            media: MediaInfo {
                container: "mp4".into(),
                duration: Time::from_secs(10),
                start: Time::ZERO,
                size_bytes: 17,
                bit_rate: None,
                video: Some(VideoInfo {
                    codec: "h264".into(),
                    width: 320,
                    height: 180,
                    display_width: 320,
                    display_height: 180,
                    rotation: 0,
                    rate: Rate::fps(30),
                    vfr: false,
                    duration: Some(Time::from_secs(10)),
                    frames: None,
                    pix_fmt: Some("yuv420p".into()),
                    color_space: None,
                    color_transfer: None,
                    color_primaries: None,
                    color_range: None,
                }),
                audio: None,
                audio_streams: 0,
            },
            drawing: None,
        },
    );
    let image = dir.join("bg.png");
    let image = ImageFile {
        fingerprint: write(&image, b"png bytes"),
        path: image.to_string_lossy().into_owned(),
        width: 4,
        height: 4,
    };
    let drawing = Drawing {
        source: DrawingSource::Svg {
            text: "<svg viewBox=\"0 0 {w} {h}\"><image href=\"bg.png\"/>{title}</svg>".into(),
            file: Some("cards/chapter.svg".into()),
            images: [("bg.png".to_string(), image)].into(),
            fonts: BTreeMap::new(),
        },
        args: [("title".to_string(), FxValue::Text("День второй".into()))].into(),
    };
    let id = p.next_drawing_id();
    let d = Asset::drawn(&id, drawing, Time::from_secs(4), &p.settings);
    p.assets.insert(id.clone(), d);
    let lut = dir.join("warm.cube");
    let font = dir.join("face.ttf");
    let mut vf = EffectDef::new("effect vf() {\n  picture | lut(\"warm.cube\")\n}");
    vf.luts.insert(
        "warm.cube".into(),
        LutFile {
            fingerprint: write(&lut, b"LUT_1D_SIZE 2\n0 0 0\n1 1 1\n"),
            path: lut.to_string_lossy().into_owned(),
        },
    );
    vf.fonts.insert(
        "face.ttf".into(),
        FontFile {
            fingerprint: write(&font, b"font bytes"),
            path: font.to_string_lossy().into_owned(),
            face: 0,
            name: "Face".into(),
        },
    );
    p.effects.insert("vf".into(), vf);
    let mut shot = Clip::new("shot1", "shot", Time::ZERO, Time::from_secs(2));
    shot.fx = vec![EffectUse::new("vf", BTreeMap::new())];
    let card = Clip::new("card", &id, Time::ZERO, Time::from_secs(2));
    let logo = Clip::new("logo", &id, Time::ZERO, Time::from_secs(1));
    for c in [shot, card, logo] {
        p.clips.insert(c.id.clone(), c);
    }
    p.main_track_mut().items = vec![
        Item::Clip {
            clip: "shot1".into(),
        },
        Item::Clip {
            clip: "card".into(),
        },
    ];
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "logo".into(),
        at: Time::ZERO,
    });
    p
}

fn opened(tag: &str) -> (PathBuf, Engine) {
    let dir = workdir(tag);
    let p = film(&dir);
    std::fs::write(dir.join("edit.cinecut"), p.to_json()).expect("a project");
    let e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).expect("a policy"),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("edit.cinecut")),
        base_dir: dir.clone(),
    })
    .expect("an engine");
    assert_eq!(e.project().assets.len(), 2, "the project was opened");
    (dir, e)
}

fn inspect(e: &mut Engine, q: &str, id: Option<&str>) -> Reply {
    let req = InspectReq {
        q: Some(q.into()),
        id: id.map(str::to_string),
        ..InspectReq::default()
    };
    e.inspect(&req, &CancelToken::new())
}

fn lint(e: &mut Engine) -> Vec<String> {
    let r = inspect(e, "lint", None);
    assert!(r.ok, "{}", r.text);
    r.text.lines().map(str::to_string).collect()
}

#[test]
fn inspect_shows_a_drawing_as_what_it_is() {
    let (dir, mut e) = opened("inspect");
    let status = inspect(&mut e, "status", None);
    assert!(
        status.text.contains(": 1 assets, 1 drawing, 3 clips"),
        "{}",
        status.text
    );

    let assets = inspect(&mut e, "assets", None);
    assert!(
        assets
            .text
            .contains("\nd1: drawing (cards/chapter.svg) 00:04.000 | 320x180 30fps | no audio"),
        "{}",
        assets.text
    );
    assert!(assets.text.contains("\nshot: shot.mp4 "), "{}", assets.text);

    let d1 = inspect(&mut e, "asset", Some("d1"));
    assert!(d1.ok, "{}", d1.text);
    for want in [
        "drawn by Cinecut from the SVG template cards/chapter.svg",
        "files: image bg.png = ",
        "arguments: title=\"День второй\"",
        "clips: card, logo",
    ] {
        assert!(d1.text.contains(want), "{want}: {}", d1.text);
    }
    assert!(
        !d1.text.contains("path:") && !d1.text.contains("shots"),
        "{}",
        d1.text
    );
    assert_eq!(
        d1.data["asset"]["drawing"]["args"]["title"]["value"],
        "День второй"
    );
    let text = &d1.data["asset"]["drawing"]["source"]["text"];
    assert!(
        text.as_str().is_some_and(|t| t.ends_with("bytes)")),
        "{text}"
    );

    // Asked to analyze, it says there is nothing to analyze instead of failing on a file.
    let req = InspectReq {
        q: Some("asset".into()),
        id: Some("d1".into()),
        analyze: true,
        ..InspectReq::default()
    };
    let r = e.inspect(&req, &CancelToken::new());
    assert!(r.ok && !r.text.contains("failed"), "{}", r.text);

    let proxy = inspect(&mut e, "proxy", Some("d1"));
    assert!(
        !proxy.ok && proxy.text.contains("is a drawing"),
        "{}",
        proxy.text
    );
    let words = inspect(&mut e, "transcript", Some("d1"));
    assert!(
        !words.ok && words.text.contains("'d1' is a drawing and has no sound"),
        "{}",
        words.text
    );
    // Its pictures are drawn directly (tests/painted.rs); it has no sound to show.
    for target in ["d1", "card"] {
        let req = WatchReq {
            target: target.into(),
            mode: Some("audio".into()),
            ..WatchReq::default()
        };
        let r = e.watch(&req, &CancelToken::new());
        assert!(
            !r.ok
                && r.text
                    .contains(&format!("'{target}' is a drawing and has no sound")),
            "{}",
            r.text
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lint_checks_the_files_drawings_and_effects_name_and_never_a_drawing_path() {
    let (dir, mut e) = opened("lint");
    let codes = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .filter(|l| l.contains("_CHANGED") || l.contains("MISSING_") || l.contains("HEAVY"))
            .cloned()
            .collect()
    };
    assert_eq!(codes(&lint(&mut e)), Vec::<String>::new());

    write(&dir.join("bg.png"), b"other png bytes");
    write(&dir.join("face.ttf"), b"other font bytes");
    write(&dir.join("warm.cube"), b"LUT_1D_SIZE 2\n0 0 0\n1 1 0.9\n");
    let found = codes(&lint(&mut e));
    let has = |sev: &str, code: &str, object: &str| {
        found
            .iter()
            .any(|l| l.contains(sev) && l.contains(code) && l.contains(object))
    };
    assert!(has("WARN", "IMAGE_CHANGED", "d1"), "{found:?}");
    assert!(has("WARN", "FONT_CHANGED", "vf"), "{found:?}");
    assert!(has("ERROR", "LUT_CHANGED", "vf"), "{found:?}");
    assert!(
        found.iter().any(|l| l.contains("font file '")
            && l.contains("(Face) changed since it was chosen; it is drawn as it is now")),
        "{found:?}"
    );
    assert_eq!(found.len(), 3, "{found:?}");

    for f in ["bg.png", "face.ttf", "warm.cube"] {
        std::fs::remove_file(dir.join(f)).expect("removed");
    }
    let found = codes(&lint(&mut e));
    for (code, object) in [
        ("MISSING_IMAGE", "d1"),
        ("MISSING_FONT", "vf"),
        ("MISSING_LUT", "vf"),
    ] {
        assert!(
            found
                .iter()
                .any(|l| l.contains("ERROR") && l.contains(code) && l.contains(object)),
            "{code}: {found:?}"
        );
    }
    assert_eq!(
        found.len(),
        3,
        "never MISSING_MEDIA for a drawing: {found:?}"
    );
    assert!(
        found
            .iter()
            .any(|l| l.contains("MISSING_LUT vf: LUT file '")
                && l.ends_with("warm.cube' is missing")),
        "the wording of clip LUTs: {found:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

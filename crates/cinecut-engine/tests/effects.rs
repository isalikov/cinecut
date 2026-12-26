//! What drawings and effects read through the engine: texts and pictures within limits, one
//! library of fonts, pictures and LUTs kept between calls (a changed file is loaded again),
//! checks of frames over it, and `inspect q=effects`.

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::fx::{MAX_IMAGE_FILE, Shelf, read_image, read_text};
use cinecut_engine::{Config, Engine, InspectReq, Reply};
use cinecut_lang::fx::{Bound, Effect, Files, Stage};
use cinecut_media::CancelToken;
use cinecut_media::probe::fingerprint;
use cinecut_model::Project;
use cinecut_model::effect::{Drawing, DrawingSource, EffectDef, EffectUse};
use cinecut_model::fx::{FxValue, ImageFile, LutFile};
use cinecut_model::project::{Asset, Clip, Item};
use cinecut_model::text::{FontFile, Weight};
use cinecut_model::time::{Rate, Time};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// RGBA, opaque red, 3x2.
const RED_3X2: [u8; 74] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 3, 0, 0, 0, 2, 8, 6, 0,
    0, 0, 157, 116, 102, 26, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31,
    134, 25, 144, 57, 0, 155, 126, 11, 245, 114, 176, 185, 60, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
    96, 130,
];
/// RGBA, half-transparent blue, 2x2.
const BLUE_2X2: [u8; 73] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0,
    0, 0, 114, 182, 13, 36, 0, 0, 0, 16, 73, 68, 65, 84, 120, 156, 99, 96, 96, 248, 223, 0, 193,
    80, 6, 0, 48, 240, 5, 253, 26, 71, 50, 251, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

fn workdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cinecut-effects-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("cards")).expect("a work folder");
    d.canonicalize().expect("a canonical work folder")
}

fn policy(dir: &Path) -> FsPolicy {
    FsPolicy::new(std::slice::from_ref(&dir.to_path_buf())).expect("a policy")
}

fn err<T: std::fmt::Debug>(r: Result<T, String>) -> String {
    r.expect_err("an error")
}

#[test]
fn texts_are_read_within_the_languages_limits() {
    let dir = workdir("texts");
    let fs = policy(&dir);
    let svg = |path: &str| read_text(&fs, &dir, path, 256 * 1024, &["svg"], "an SVG file");
    std::fs::write(dir.join("cards/c.svg"), "<svg>{title} — День</svg>").expect("svg");
    assert_eq!(
        svg("cards/c.svg").expect("read"),
        "<svg>{title} — День</svg>"
    );
    let abs = dir.join("cards/c.svg");
    assert!(svg(&abs.to_string_lossy()).is_ok(), "absolute paths too");

    std::fs::write(dir.join("notes.txt"), "<svg/>").expect("txt");
    assert_eq!(
        err(svg("notes.txt")),
        "'notes.txt' is not an SVG file (.svg)"
    );
    let pack = read_text(&fs, &dir, "notes.txt", 10, &["cine"], "a file of effects");
    assert_eq!(err(pack), "'notes.txt' is not a file of effects (.cine)");
    std::fs::write(dir.join("big.svg"), vec![b' '; 256 * 1024 + 1]).expect("big");
    assert_eq!(err(svg("big.svg")), "'big.svg' is larger than 262144 bytes");
    std::fs::write(dir.join("bad.svg"), [b'<', 0xff, 0xfe, b'>']).expect("bad");
    assert!(err(svg("bad.svg")).starts_with("'bad.svg' is not UTF-8 text"));
    assert!(err(svg("gone.svg")).contains("cannot open 'gone.svg'"));
    let outside = workdir("texts-outside");
    std::fs::write(outside.join("x.svg"), "<svg/>").expect("outside");
    assert!(
        err(svg(&outside.join("x.svg").to_string_lossy())).contains("outside the allowed roots")
    );
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(outside);
}

#[test]
fn pictures_are_png_or_jpeg_within_limits_that_name_themselves() {
    let dir = workdir("images");
    let fs = policy(&dir);
    std::fs::write(dir.join("red.png"), RED_3X2).expect("png");
    let red = read_image(&fs, &dir, "red.png").expect("a picture");
    assert_eq!((red.width, red.height), (3, 2));
    assert_eq!(red.path, dir.join("red.png").to_string_lossy());
    assert_eq!(
        red.fingerprint,
        fingerprint(&dir.join("red.png")).expect("fp")
    );

    std::fs::write(dir.join("logo.gif"), b"GIF89a").expect("gif");
    assert_eq!(
        err(read_image(&fs, &dir, "logo.gif")),
        "'logo.gif' is not a PNG or JPEG picture (.png, .jpg or .jpeg)"
    );
    std::fs::write(dir.join("fake.png"), b"not a picture at all").expect("fake");
    assert!(err(read_image(&fs, &dir, "fake.png")).starts_with("'fake.png': not a PNG or JPEG"));
    let big = std::fs::File::create(dir.join("big.png")).expect("big");
    big.set_len(MAX_IMAGE_FILE + 1).expect("a sparse file");
    assert_eq!(
        err(read_image(&fs, &dir, "big.png")),
        "'big.png' is larger than 32 MB; drawings take picture files of at most 32 MB"
    );
    // A header that claims 20000x20000 pixels.
    let mut huge = RED_3X2.to_vec();
    huge[16..20].copy_from_slice(&20_000u32.to_be_bytes());
    huge[20..24].copy_from_slice(&20_000u32.to_be_bytes());
    std::fs::write(dir.join("huge.png"), huge).expect("huge");
    let e = err(read_image(&fs, &dir, "huge.png"));
    assert!(
        e.starts_with("'huge.png': the picture is 20000x20000 pixels"),
        "{e}"
    );
    assert!(e.contains("at most 16.8 million pixels"), "{e}");

    if common::ffmpeg_available() {
        let out = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=green:s=6x4")
            .args(["-frames:v", "1"])
            .arg(dir.join("green.jpg"))
            .output()
            .expect("ffmpeg");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let green = read_image(&fs, &dir, "green.jpg").expect("a JPEG");
        assert_eq!((green.width, green.height), (6, 4));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A drawing showing the picture `logo` and a line of text in the font `face`.
fn card(logo: &ImageFile, face: &FontFile) -> Bound {
    let svg = "<svg viewBox=\"0 0 {w} {h}\"><image href=\"{logo}\" width=\"10\" height=\"10\"/>\
               <text x=\"2\" y=\"20\" font-family=\"{face}\" font-size=\"8\">День</text></svg>";
    let fx = Effect::drawing(
        svg,
        Some("cards/c.svg"),
        &["logo", "face"],
        &Files::default(),
    )
    .expect("a drawing");
    let args = BTreeMap::from([
        ("logo".to_string(), FxValue::Image(logo.clone())),
        ("face".to_string(), FxValue::Font(face.clone())),
    ]);
    let stage = Stage {
        width: 64,
        height: 36,
        fps: Rate::fps(30),
        frames: 30,
    };
    fx.bind(&args, stage).expect("bound")
}

#[test]
fn one_library_is_kept_and_a_changed_file_is_loaded_again() {
    let dir = workdir("shelf");
    let fs = policy(&dir);
    std::fs::write(dir.join("logo.png"), RED_3X2).expect("png");
    let logo = read_image(&fs, &dir, "logo.png").expect("a picture");
    let (inter, name) = cinecut_perception::text::bundled_font(Weight::Bold);
    std::fs::write(dir.join("face.ttf"), inter).expect("font");
    let face = FontFile {
        path: dir.join("face.ttf").to_string_lossy().into_owned(),
        fingerprint: fingerprint(&dir.join("face.ttf")).expect("fp"),
        face: 0,
        name: name.into(),
    };
    let bound = card(&logo, &face);
    let (images, fonts) = (vec![logo.clone()], vec![face.clone()]);
    assert_eq!(bound.files(), (images.clone(), fonts.clone()));
    let mut shelf = Shelf::new();
    let at = Time::ZERO;

    // Without its files the drawing cannot be checked; the shelf loads what it names first.
    let e = cinecut_effects::check(&bound, &cinecut_effects::Library::new(), at)
        .expect_err("not loaded");
    assert!(e.message.contains("is not loaded"), "{e}");
    shelf.check_frame(&fs, &dir, &bound, at).expect("checked");
    assert_eq!(shelf.len(), 2);

    // Unchanged files: the same library, nothing read again.
    let a = shelf.load(&fs, &dir, &images, &fonts, &[]).expect("loaded");
    let b = shelf.load(&fs, &dir, &images, &fonts, &[]).expect("loaded");
    assert!(Arc::ptr_eq(&a, &b));
    drop(b);

    // The file changed under the same path and the same recorded reference: it is loaded as it
    // is now (here: no picture any more), in a new library while `a` is still drawing.
    std::fs::write(dir.join("logo.png"), b"no longer a picture").expect("changed");
    let e = shelf
        .check_frame(&fs, &dir, &bound, at)
        .expect_err("read again");
    assert!(e.message.contains("not a PNG or JPEG"), "{e}");
    std::fs::write(dir.join("logo.png"), BLUE_2X2).expect("changed again");
    shelf
        .check_frame(&fs, &dir, &bound, at)
        .expect("drawn as it is now");
    let c = shelf.load(&fs, &dir, &images, &fonts, &[]).expect("loaded");
    assert!(
        !Arc::ptr_eq(&a, &c),
        "the library `a` was not changed under its users"
    );
    drop((a, c));

    std::fs::remove_file(dir.join("face.ttf")).expect("removed");
    let e = shelf
        .check_frame(&fs, &dir, &bound, at)
        .expect_err("missing");
    assert!(e.message.starts_with("font file '"), "{e}");
    let _ = std::fs::remove_dir_all(dir);
}

fn effects_film(dir: &Path) -> Project {
    let mut p = Project::new("effects");
    p.settings.width = 320;
    p.settings.height = 180;
    p.settings.fps = Rate::fps(30);
    let defs = [
        (
            "vf",
            "effect vf(label=\"REC\", size=0.05) {\n  picture | opacity(1 - size)\n  draw(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><text>{label}</text></svg>\"\"\")\n}",
        ),
        (
            "title",
            "effect title(name, sub=\"\") {\n  draw(\"\"\"<svg viewBox=\"0 0 {w} {h}\"><text>{name} {sub}</text></svg>\"\"\")\n}",
        ),
        ("calm", "effect calm() {\n  picture\n}"),
        ("broken", "effect broken() {\n  picture | opacty(1)\n}"),
    ];
    for (name, source) in defs {
        p.effects.insert(name.into(), EffectDef::new(source));
    }
    let drawing = Drawing {
        source: DrawingSource::Effect {
            name: "title".into(),
        },
        args: BTreeMap::from([("name".to_string(), FxValue::Text("Анна".into()))]),
    };
    let id = p.next_drawing_id();
    let d = Asset::drawn(&id, drawing, Time::from_secs(3), &p.settings);
    p.assets.insert(id.clone(), d);
    for (cid, asset) in [
        ("c1", id.as_str()),
        ("c2", id.as_str()),
        ("t1", id.as_str()),
    ] {
        let mut c = Clip::new(cid, asset, Time::ZERO, Time::from_secs(1));
        if cid != "t1" {
            c.fx = vec![EffectUse::new("vf", BTreeMap::new())];
        }
        p.clips.insert(cid.into(), c);
    }
    p.main_track_mut().items = ["c1", "c2", "t1"]
        .map(|c| Item::Clip { clip: c.into() })
        .to_vec();
    std::fs::write(dir.join("edit.cinecut"), p.to_json()).expect("a project");
    p
}

fn inspect(e: &mut Engine, id: Option<&str>, limit: Option<usize>, offset: Option<usize>) -> Reply {
    let req = InspectReq {
        q: Some("effects".into()),
        id: id.map(str::to_string),
        limit,
        offset,
        ..InspectReq::default()
    };
    e.inspect(&req, &CancelToken::new())
}

#[test]
fn inspect_lists_effects_with_parameters_and_uses_and_shows_a_source() {
    let dir = workdir("inspect");
    let p = effects_film(&dir);
    let mut e = Engine::new(Config {
        fs: policy(&dir),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("edit.cinecut")),
        base_dir: dir.clone(),
    })
    .expect("an engine");
    assert_eq!(e.project().effects.len(), 4);

    let all = inspect(&mut e, None, None, None);
    assert!(all.ok, "{}", all.text);
    let lines: Vec<&str> = all.text.lines().collect();
    assert_eq!(lines[0], "effects: 4");
    assert!(
        lines[1].starts_with("broken: does not compile (line 2:")
            && lines[1].ends_with(" — unused"),
        "{}",
        lines[1]
    );
    assert_eq!(lines[2], "calm() — on clips: unused");
    assert_eq!(lines[3], "title(name, sub=\"\") — a drawing: drawn as d1");
    assert_eq!(lines[4], "vf(label=\"REC\", size=0.05) — on clips: c1, c2");
    assert_eq!(lines[5], "(id=NAME shows a definition's source)");
    assert_eq!(lines.len(), 6);

    let page = inspect(&mut e, None, Some(2), Some(1));
    assert!(
        page.text.starts_with("effects: 4 (showing 2-3)\ncalm() "),
        "{}",
        page.text
    );

    let vf = inspect(&mut e, Some("vf"), None, None);
    assert!(vf.ok, "{}", vf.text);
    assert!(
        vf.text
            .starts_with("vf(label=\"REC\", size=0.05) — on clips: c1, c2\nsource:\n"),
        "{}",
        vf.text
    );
    assert!(vf.text.ends_with(&p.effects["vf"].source), "{}", vf.text);
    assert_eq!(vf.data["params"][0]["name"], "label");
    assert_eq!(vf.data["params"][0]["default"], "\"REC\"");
    assert_eq!(vf.data["params"][1]["default"], "0.05");
    assert_eq!(vf.data["clips"], serde_json::json!(["c1", "c2"]));

    let title = inspect(&mut e, Some("title"), None, None);
    assert_eq!(
        title.data["params"][0]["default"],
        serde_json::Value::Null,
        "required"
    );
    assert_eq!(title.data["drawings"], serde_json::json!(["d1"]));
    let nope = inspect(&mut e, Some("nope"), None, None);
    assert!(!nope.ok);
    assert_eq!(
        nope.text,
        "ERR no effect 'nope' (effects: broken, calm, title, vf)"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The language reaches all of the above only through `Host`.
#[test]
fn the_host_reads_texts_and_pictures_and_checks_frames() {
    use cinecut_engine::cache::Cache;
    use cinecut_engine::host::EngineHost;
    use cinecut_lang::{Host, TextFile};
    let dir = workdir("host");
    let fs = policy(&dir);
    let cache = Cache::new(dir.join(".cache"), "test");
    let cancel = CancelToken::new();
    let mut shelf = Shelf::new();
    let mut host = EngineHost {
        backend: None,
        backend_err: "no backend in this test",
        fs: &fs,
        base: &dir,
        cache: &cache,
        cancel: &cancel,
        transcript_key: None,
        shelf: &mut shelf,
    };
    std::fs::write(dir.join("cards/c.svg"), "<svg/>").expect("svg");
    std::fs::write(dir.join("news.cine"), "effect e() { picture }").expect("pack");
    assert_eq!(
        host.read_text("cards/c.svg", TextFile::Drawing)
            .expect("svg"),
        "<svg/>"
    );
    assert_eq!(
        host.read_text("news.cine", TextFile::Drawing)
            .expect_err("not svg"),
        "'news.cine' is not an SVG file (.svg)"
    );
    assert!(host.read_text("news.cine", TextFile::Pack).is_ok());
    assert_eq!(
        host.read_text("cards/c.svg", TextFile::Pack)
            .expect_err("not a pack"),
        "'cards/c.svg' is not a file of effects (.cine)"
    );
    std::fs::write(dir.join("logo.png"), RED_3X2).expect("png");
    let logo = host.read_image("logo.png").expect("a picture");
    assert_eq!((logo.width, logo.height), (3, 2));

    // The files of a frame are found and loaded before the check.
    let (inter, name) = cinecut_perception::text::bundled_font(Weight::Regular);
    std::fs::write(dir.join("face.ttf"), inter).expect("font");
    let face = FontFile {
        path: dir.join("face.ttf").to_string_lossy().into_owned(),
        fingerprint: fingerprint(&dir.join("face.ttf")).expect("fp"),
        face: 0,
        name: name.into(),
    };
    let bound = card(&logo, &face);
    host.check_frame(&bound, Time::ZERO).expect("checked");
    std::fs::remove_file(dir.join("logo.png")).expect("removed");
    let e = host.check_frame(&bound, Time::ZERO).expect_err("missing");
    assert!(e.message.starts_with("image file '"), "{e}");
    assert_eq!(shelf.len(), 2, "the shelf the engine keeps holds them");
    let _ = std::fs::remove_dir_all(dir);
}

/// The paints of a render: their files loaded once, and keys of their pictures that follow the
/// files as they are now.
#[test]
fn prepared_paints_key_their_pictures_by_the_files_as_they_are_now() {
    let dir = workdir("prepare");
    let fs = policy(&dir);
    std::fs::write(dir.join("bg.png"), RED_3X2).expect("png");
    let bg = read_image(&fs, &dir, "bg.png").expect("a picture");
    let mut p = Project::new("prepare");
    (p.settings.width, p.settings.height) = (320, 180);
    let drawing = Drawing {
        source: DrawingSource::Svg {
            text: "<svg viewBox=\"0 0 {w} {h}\"><image href=\"{bg}\"/></svg>".into(),
            file: None,
            images: BTreeMap::new(),
            fonts: BTreeMap::new(),
        },
        args: BTreeMap::from([("bg".to_string(), FxValue::Image(bg))]),
    };
    let id = p.next_drawing_id();
    let d = Asset::drawn(&id, drawing, Time::from_secs(2), &p.settings);
    p.assets.insert(id.clone(), d);
    p.clips.insert(
        "card".into(),
        Clip::new("card", &id, Time::ZERO, Time::from_secs(1)),
    );
    p.main_track_mut().items = vec![Item::Clip {
        clip: "card".into(),
    }];
    let plan = cinecut_model::plan::plan(&p, None).expect("a plan");
    let paint = plan.segments[0].paint.as_deref().expect("a paint").clone();
    let mut shelf = Shelf::new();
    let a = shelf.prepare(&fs, &dir, [&paint]).expect("prepared");
    assert_eq!(shelf.len(), 1);
    let ka = a.key(&paint).expect("a key").to_string();
    let b = shelf.prepare(&fs, &dir, [&paint]).expect("prepared");
    assert_eq!(
        b.key(&paint),
        Some(ka.as_str()),
        "unchanged files, the same key"
    );
    assert!(
        Arc::ptr_eq(&a.library, &b.library),
        "and nothing loaded again"
    );
    drop((a, b));

    std::fs::write(dir.join("bg.png"), BLUE_2X2).expect("changed");
    let c = shelf.prepare(&fs, &dir, [&paint]).expect("prepared");
    let kc = c.key(&paint).expect("a key");
    assert_ne!(
        kc, ka,
        "a changed picture never reuses pictures of the old one"
    );
    assert_ne!(kc, paint.key());
    std::fs::write(dir.join("bg.png"), RED_3X2).expect("back");
    let d = shelf.prepare(&fs, &dir, [&paint]).expect("prepared");
    assert_eq!(
        d.key(&paint),
        Some(ka.as_str()),
        "the same content, the same key"
    );

    std::fs::remove_file(dir.join("bg.png")).expect("removed");
    let e = shelf.prepare(&fs, &dir, [&paint]).expect_err("missing");
    assert!(e.starts_with("image file '"), "{e}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn prepared_paints_load_the_luts_their_effects_use() {
    let dir = workdir("luts");
    let fs = policy(&dir);
    let cube = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
    std::fs::write(dir.join("grade.cube"), cube).expect("cube");
    let lut = LutFile {
        path: dir.join("grade.cube").to_string_lossy().into_owned(),
        fingerprint: fingerprint(&dir.join("grade.cube")).expect("fp"),
    };
    let mut p = Project::new("luts");
    (p.settings.width, p.settings.height) = (320, 180);
    let mut def = EffectDef::new("effect graded() {\n  picture | lut(\"grade.cube\")\n}");
    def.luts.insert("grade.cube".into(), lut);
    p.effects.insert("graded".into(), def.clone());
    let drawing = Drawing {
        source: DrawingSource::Svg {
            text: "<svg viewBox=\"0 0 {w} {h}\"><rect width=\"{w}\" height=\"{h}\"/></svg>".into(),
            file: None,
            images: BTreeMap::new(),
            fonts: BTreeMap::new(),
        },
        args: BTreeMap::new(),
    };
    let id = p.next_drawing_id();
    p.assets.insert(
        id.clone(),
        Asset::drawn(&id, drawing, Time::from_secs(2), &p.settings),
    );
    let mut c = Clip::new("card", &id, Time::ZERO, Time::from_secs(1));
    c.fx = vec![EffectUse::new("graded", BTreeMap::new())];
    p.clips.insert("card".into(), c);
    p.main_track_mut().items = vec![Item::Clip {
        clip: "card".into(),
    }];
    let plan = cinecut_model::plan::plan(&p, None).expect("a plan");
    let paint = plan.segments[0].paint.as_deref().expect("a paint").clone();
    assert_eq!(paint.files().luts.len(), 1);

    let none = BTreeMap::new();
    let (no_images, no_fonts) = (BTreeMap::new(), BTreeMap::new());
    let files = Files {
        drawings: &none,
        images: &no_images,
        fonts: &no_fonts,
        luts: &def.luts,
    };
    let stage = Stage {
        width: 320,
        height: 180,
        fps: Rate::fps(30),
        frames: 30,
    };
    let bound = (Effect::compile(&def.source, &files).expect("compiled"))
        .bind(&BTreeMap::new(), stage)
        .expect("bound");
    let e = cinecut_effects::check(&bound, &cinecut_effects::Library::new(), Time::ZERO)
        .expect_err("no LUT loaded");
    assert!(e.message.contains("LUT"), "{e}");
    let mut shelf = Shelf::new();
    shelf
        .check_frame(&fs, &dir, &bound, Time::ZERO)
        .expect("the frame's LUT is loaded for its check");
    let ready = shelf.prepare(&fs, &dir, [&paint]).expect("prepared");
    cinecut_effects::check(&bound, &ready.library, Time::ZERO).expect("the LUT is loaded");

    // Not a LUT any more: the error names the file.
    std::fs::write(dir.join("grade.cube"), "LUT_3D_SIZE 2\n0 0 0\n").expect("changed");
    let e = shelf.prepare(&fs, &dir, [&paint]).expect_err("not usable");
    assert!(e.contains("grade.cube"), "{e}");
    let _ = std::fs::remove_dir_all(dir);
}

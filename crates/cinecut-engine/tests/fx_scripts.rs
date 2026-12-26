//! Scripts with drawings and effects through the engine: evaluating one again with
//! `replace=true` changes nothing (the drawings are used again, the content id stays), and undo
//! and redo bring back each state exactly; the frames are checked by the engine's own host. No
//! media needed for these: the effects lie over drawings.
//!
//! Every example of the documentation runs here too: the code blocks of the section "Drawings
//! and effects" of docs/LANGUAGE.md, the indented blocks of `inspect q=spec topic=effects` and
//! the code blocks of docs/EFFECTS.md (with examples/effects.cine as the pack it imports), each
//! set on a project of its own (with footage, so FFmpeg is needed). A block whose first line is
//! `# path.cine` or `<!-- path.svg -->` is a file: all of them are written first. The other
//! blocks run in order: one with lines `ERR …` holds scripts that must fail with exactly that
//! first line, any other block is a script that must succeed. The scripts of EFFECTS.md each
//! build the whole edit and must leave no lint warning.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, InspectReq};
use cinecut_media::CancelToken;
use std::path::{Path, PathBuf};

/// A script with an effect defined in it, one from a pack with a drawing next to the pack, a
/// drawing from a file and one written inline.
const SCRIPT: &str = r##"project(fps=25, size=(640,360))
import("packs/news.cine")
effect border(k=0.5) {
  picture | grade(saturation=k)
  draw("""<svg viewBox="0 0 {w} {h}"><rect x="8" y="8" width="{w - 16}" height="{h - 16}" fill="none" stroke="white" stroke-width="{1 + 3 * p}"/></svg>""")
}
card = draw("cards/card.svg", dur=1s, title="Day two") | border(k=0.2)
strip = strap(name="Ann", dur=1s)
outro = draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h}" fill="#000"/></svg>""", dur=0.5s)
timeline(card, strip, outro)
"##;

fn workdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cinecut-fx-scripts-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("cards")).unwrap();
    std::fs::create_dir_all(d.join("packs/cards")).unwrap();
    std::fs::write(
        d.join("cards/card.svg"),
        "<svg viewBox=\"0 0 {w} {h}\">\n  <rect width=\"{w}\" height=\"{h}\" fill=\"#123\"/>\n  <rect x=\"40\" y=\"{h - 60}\" width=\"{(w - 80) * p}\" height=\"{4 + len(title)}\" fill=\"#fc0\"/>\n</svg>\n",
    )
    .unwrap();
    std::fs::write(
        d.join("packs/news.cine"),
        "# Straps for the news.\neffect strap(name=\"\") {\n  draw(\"cards/strap.svg\", who=name)\n}\n",
    )
    .unwrap();
    std::fs::write(
        d.join("packs/cards/strap.svg"),
        "<svg viewBox=\"0 0 {w} {h}\"><rect x=\"20\" y=\"{h - 80}\" width=\"{w / 2}\" height=\"{40 + len(who)}\" fill=\"#036\" opacity=\"{min(1, t * 4)}\"/></svg>\n",
    )
    .unwrap();
    d.canonicalize().unwrap()
}

fn engine(dir: &Path) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(&[dir.to_path_buf()]).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join("edit.cinecut")),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, src: &str, replace: bool) -> String {
    let opts = EvalOpts {
        replace,
        ..EvalOpts::default()
    };
    let r = e.eval(src, &opts, &CancelToken::new());
    assert!(r.ok, "{}", r.text);
    r.text
}

fn tx(e: &mut Engine, action: &str) {
    let r = e.tx(action, None, None);
    assert!(r.ok, "{action}: {}", r.text);
}

#[test]
fn a_script_with_effects_evaluated_again_with_replace_changes_nothing() {
    let dir = workdir("replace");
    let mut e = engine(&dir);
    eval(&mut e, SCRIPT, true);
    let p = e.project().clone();
    assert_eq!(p.effects.keys().collect::<Vec<_>>(), ["border", "strap"]);
    let drawn: Vec<&String> = p.assets.keys().collect();
    assert_eq!(drawn, ["d1", "d2", "d3"]);
    assert_eq!(p.clips["card"].fx.len(), 1);
    assert_eq!(p.version, 2);
    for _ in 0..2 {
        let text = eval(&mut e, SCRIPT, true);
        assert!(text.contains("diff: none"), "{text}");
        assert_eq!(e.project().content_id(), p.content_id());
        assert_eq!(e.project().to_json(), p.to_json());
    }
}

#[test]
fn undo_and_redo_bring_back_scripts_with_effects() {
    let dir = workdir("undo");
    let mut e = engine(&dir);
    let empty = e.project().to_json();
    eval(&mut e, SCRIPT, false);
    let first = e.project().to_json();
    // A new definition, another value and an effect taken off.
    eval(
        &mut e,
        "effect border(k=0.5) {\n  picture | opacity(k)\n}\ncard = card | remove_effects() | border(k=0.9)\nstrip = strap(name=\"Bea\", dur=1s)\ntimeline(card, strip, outro)\n",
        false,
    );
    let second = e.project().to_json();
    let second_id = e.project().content_id();
    assert_ne!(second, first);
    assert!(second.contains("opacity(k)") && second.contains("\"Bea\""));
    tx(&mut e, "undo");
    assert_eq!(e.project().to_json(), first);
    tx(&mut e, "undo");
    assert_eq!(e.project().to_json(), empty);
    assert!(e.project().effects.is_empty() && e.project().version == 1);
    tx(&mut e, "redo");
    assert_eq!(e.project().to_json(), first);
    tx(&mut e, "redo");
    assert_eq!(e.project().to_json(), second);
    // The project file holds the last state, and a new engine on it reads it back (all but the
    // count of saves).
    drop(e);
    let e = engine(&dir);
    assert_eq!(e.project().content_id(), second_id);
}

// ---- the examples of the documentation ----

/// RGBA, opaque red, 3x2.
const RED_3X2: [u8; 74] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 3, 0, 0, 0, 2, 8, 6, 0,
    0, 0, 157, 116, 102, 26, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31,
    134, 25, 144, 57, 0, 155, 126, 11, 245, 114, 176, 185, 60, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
    96, 130,
];

/// The fenced code blocks of the section `## {title}` of a Markdown text (its `###` parts
/// included), each as its lines.
fn markdown_blocks(text: &str, title: &str) -> Vec<Vec<String>> {
    let start = text
        .find(&format!("\n## {title}\n"))
        .unwrap_or_else(|| panic!("no section '{title}'"));
    let body = &text[start + 1..];
    let end = body[3..].find("\n## ").map_or(body.len(), |i| i + 3);
    fenced_blocks(&body[..end], title)
}

/// The fenced code blocks of a Markdown text, each as its lines.
fn fenced_blocks(text: &str, title: &str) -> Vec<Vec<String>> {
    let mut blocks = Vec::new();
    let mut open: Option<Vec<String>> = None;
    for line in text.lines() {
        match (&mut open, line.starts_with("```")) {
            (None, true) => open = Some(Vec::new()),
            (Some(_), true) => blocks.extend(open.take()),
            (Some(b), false) => b.push(line.to_string()),
            (None, false) => {}
        }
    }
    assert!(open.is_none(), "a code block of '{title}' is not closed");
    blocks
}

/// The runs of lines indented by two spaces in a topic, without the indent.
fn indented_blocks(text: &str) -> Vec<Vec<String>> {
    let mut blocks: Vec<Vec<String>> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        match line.strip_prefix("  ") {
            Some(code) => {
                if !open {
                    blocks.push(Vec::new());
                    open = true;
                }
                blocks.last_mut().unwrap().push(code.to_string());
            }
            None => open = false,
        }
    }
    blocks
}

/// A project with footage (`talk.mp4`, `cam.mp4`), a picture (`logo.png`) and a font
/// (`fonts/Brand.ttf`), or `None` without FFmpeg.
fn example_dir(tag: &str) -> Option<PathBuf> {
    if !common::ffmpeg_available() {
        return None;
    }
    let d = workdir(tag);
    let talk = d.join("talk.mp4");
    let out = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x180:rate=25:duration=8")
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=8",
        ])
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
        ])
        .args(["-c:a", "aac", "-shortest"])
        .arg(&talk)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::copy(&talk, d.join("cam.mp4")).unwrap();
    std::fs::write(d.join("logo.png"), RED_3X2).unwrap();
    std::fs::create_dir_all(d.join("fonts")).unwrap();
    let font = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-SemiBold.ttf");
    std::fs::copy(font, d.join("fonts/Brand.ttf")).unwrap();
    Some(d)
}

/// The file a block is, if its first line names one.
fn file_of(block: &[String]) -> Option<String> {
    let first = block.first()?.trim();
    let path = first
        .strip_prefix("# ")
        .filter(|p| p.ends_with(".cine"))
        .or_else(|| {
            first
                .strip_prefix("<!-- ")
                .and_then(|r| r.strip_suffix(" -->"))
                .filter(|p| p.ends_with(".svg"))
        })?;
    Some(path.to_string())
}

/// Writes the file blocks, then runs the others in order on the project in `dir`; returns how
/// many scripts ran. `clean`: each script builds the whole edit (`replace`), and one that runs
/// must leave no lint warning (`inspect q=lint`, flashes included).
fn run_examples(dir: &Path, blocks: &[Vec<String>], doc: &str, clean: bool) -> usize {
    for block in blocks {
        if let Some(path) = file_of(block) {
            let target = dir.join(&path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, block.join("\n") + "\n").unwrap();
        }
    }
    let mut e = engine(dir);
    let opts = EvalOpts {
        replace: clean,
        ..EvalOpts::default()
    };
    let mut scripts = 0;
    let mut wrong = Vec::new();
    for block in blocks {
        if file_of(block).is_some() {
            continue;
        }
        if block.iter().any(|l| l.starts_with("ERR ")) {
            let mut script = Vec::new();
            for line in block {
                let Some(want) = line.strip_prefix("ERR ") else {
                    script.push(line.as_str());
                    continue;
                };
                let src = script.join("\n");
                let r = e.eval(&src, &opts, &CancelToken::new());
                let got = r.text.lines().next().unwrap_or_default();
                if r.ok || got != format!("ERR {want}") {
                    wrong.push(format!("{src}\n  want: ERR {want}\n  got:  {got}"));
                }
                script.clear();
                scripts += 1;
            }
            assert!(
                script.is_empty(),
                "{doc}: lines after the last ERR: {script:?}"
            );
            continue;
        }
        let src = block.join("\n");
        let r = e.eval(&src, &opts, &CancelToken::new());
        if !r.ok {
            wrong.push(format!("{src}\n  fails: {}", r.text));
        } else if clean {
            let lint = e.inspect(
                &InspectReq {
                    q: Some("lint".into()),
                    ..InspectReq::default()
                },
                &CancelToken::new(),
            );
            let warnings: Vec<&str> = (lint.text.lines())
                .filter(|l| l.starts_with("WARN ") || l.starts_with("ERROR "))
                .collect();
            if !lint.ok || !warnings.is_empty() {
                wrong.push(format!("{src}\n  lint: {}", lint.text));
            }
        }
        scripts += 1;
    }
    assert!(
        wrong.is_empty(),
        "{doc}: examples that do not run as written:\n\n{}",
        wrong.join("\n\n")
    );
    scripts
}

#[test]
fn every_example_of_the_language_reference_runs() {
    let Some(dir) = example_dir("language") else {
        return;
    };
    let text = include_str!("../../../docs/LANGUAGE.md");
    let blocks = markdown_blocks(text, "Drawings and effects");
    let scripts = run_examples(&dir, &blocks, "LANGUAGE.md", false);
    assert!(scripts >= 5, "only {scripts} examples");
}

#[test]
fn every_example_of_the_effects_topic_runs() {
    let Some(dir) = example_dir("topic") else {
        return;
    };
    let topic = cinecut_lang::topic("effects").expect("the topic effects");
    let blocks = indented_blocks(topic);
    let scripts = run_examples(&dir, &blocks, "topic effects", false);
    assert!(scripts >= 3, "only {scripts} examples");
}

#[test]
fn every_example_of_the_effects_guide_runs() {
    let Some(dir) = example_dir("guide") else {
        return;
    };
    // The pack the guide imports is the one in the repository.
    let pack = include_str!("../../../examples/effects.cine");
    std::fs::create_dir_all(dir.join("packs")).unwrap();
    std::fs::write(dir.join("packs/effects.cine"), pack).unwrap();
    let text = include_str!("../../../docs/EFFECTS.md").replace("\r\n", "\n");
    let blocks = fenced_blocks(&text, "EFFECTS.md");
    // Every definition of the pack is used by the script that imports it.
    let import = (blocks.iter())
        .find(|b| {
            b.iter()
                .any(|l| l.contains("import(\"packs/effects.cine\")"))
        })
        .expect("a script of the guide imports packs/effects.cine")
        .join("\n");
    let names: Vec<&str> = (pack.lines())
        .filter_map(|l| l.strip_prefix("effect "))
        .filter_map(|l| l.split('(').next())
        .collect();
    assert!(names.len() >= 4, "the pack defines {names:?}");
    for name in &names {
        assert!(
            import.contains(&format!("{name}(")),
            "the guide's import script does not use {name}"
        );
    }
    let scripts = run_examples(&dir, &blocks, "EFFECTS.md", true);
    assert!(scripts >= 10, "only {scripts} examples");
}

/// The `.cube` file of the example of docs/PROJECT_FORMAT.md.
const WARM_CUBE: &str = "LUT_3D_SIZE 2\n0.0 0.0 0.0\n1.0 0.0 0.0\n0.0 1.0 0.0\n1.0 1.0 0.0\n0.0 0.0 0.9\n1.0 0.0 0.9\n0.0 1.0 0.9\n1.0 1.0 0.9\n";

#[test]
fn the_example_of_the_project_format_is_what_the_engine_writes() {
    let Some(dir) = example_dir("format") else {
        return;
    };
    let text = include_str!("../../../docs/PROJECT_FORMAT.md").replace("\r\n", "\n");
    let blocks = markdown_blocks(&text, "Version 2: drawings and effects");
    let [script, json] = &blocks[..] else {
        panic!(
            "the section has {} code blocks, not a script and a file",
            blocks.len()
        );
    };
    let documented: serde_json::Value = serde_json::from_str(&json.join("\n")).unwrap();
    // The drawing files are the texts the file keeps; the font, picture and LUT are the test's.
    let svg = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    std::fs::write(
        dir.join("card.svg"),
        svg(&documented["assets"]["d1"]["drawing"]["source"]["text"]),
    )
    .unwrap();
    std::fs::write(
        dir.join("badge.svg"),
        svg(&documented["effects"]["tint"]["drawings"]["badge.svg"]),
    )
    .unwrap();
    std::fs::write(dir.join("warm.cube"), WARM_CUBE).unwrap();
    std::fs::copy(dir.join("fonts/Brand.ttf"), dir.join("Brand.ttf")).unwrap();

    let mut e = engine(&dir);
    eval(&mut e, &script.join("\n"), false);
    drop(e);
    // As if written in /abs/demo: paths moved, the fingerprints of drawings that name files
    // made again, and the footage (encoded here by the FFmpeg at hand) taken from the document.
    let file = std::fs::read_to_string(dir.join("edit.cinecut")).unwrap();
    let file = file.replace(dir.to_str().unwrap(), "/abs/demo");
    let mut p = cinecut_model::Project::from_json(&file).unwrap();
    let settings = p.settings.clone();
    for a in p.assets.values_mut() {
        if let Some(d) = a.drawing.as_deref() {
            let made =
                cinecut_model::project::Asset::drawn("", d.clone(), a.media.duration, &settings);
            a.fingerprint = made.fingerprint;
        }
    }
    let mut written: serde_json::Value = serde_json::from_str(&p.to_json()).unwrap();
    written["assets"]["talk"] = documented["assets"]["talk"].clone();
    assert_eq!(
        written, documented,
        "PROJECT_FORMAT.md: the file the engine writes for the script differs from the document"
    );
}

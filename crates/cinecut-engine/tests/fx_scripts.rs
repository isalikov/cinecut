//! Scripts with drawings and effects through the engine: evaluating one again with
//! `replace=true` changes nothing (the drawings are used again, the content id stays), and undo
//! and redo bring back each state exactly. The frames are checked by the engine's own host. No
//! media needed: the effects lie over drawings.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts};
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

//! The cross-project annotation library: notes one project writes about a file appear in
//! another project that uses the same file (matched by fingerprint, with `source=library`),
//! follow edits and deletions, and are not repeated when the second project has the same note.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, InspectReq};
use cinecut_media::CancelToken;
use std::path::Path;

fn engine(dir: &Path, project: &str) -> Engine {
    Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir.to_path_buf())).unwrap(),
        cache_dir: dir.join(".cache"),
        project: Some(dir.join(project)),
        base_dir: dir.to_path_buf(),
    })
    .unwrap()
}

fn eval(e: &mut Engine, code: &str) {
    let r = e.eval(code, &EvalOpts::default(), &CancelToken::new());
    assert!(r.ok, "{}", r.text);
}

fn notes(e: &mut Engine) -> String {
    let r = e.inspect(
        &InspectReq {
            q: Some("annotations".into()),
            ..Default::default()
        },
        &CancelToken::new(),
    );
    assert!(r.ok, "{}", r.text);
    r.text
}

#[test]
fn notes_travel_between_projects_by_fingerprint() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("library");
    let mut a = engine(&dir, "a.cinecut");
    eval(
        &mut a,
        "red = load(\"red.mp4\")\nhero = annotate(red, 1s, 2s, \"hero shot\", tags=[\"best\"])",
    );
    // A second project loads the same file under another name.
    let mut b = engine(&dir, "b.cinecut");
    eval(&mut b, "clipfile = load(\"red.mp4\")");
    let text = notes(&mut b);
    assert!(
        text.contains("annotations: 1")
            && text.contains("clipfile 00:01.000-00:02.000 \"hero shot\" #best by agent source=library (a.cinecut #hero)"),
        "{text}"
    );
    // Edits and deletions in the first project follow; the second project's own notes are
    // listed first and a note it shares is not repeated.
    eval(
        &mut a,
        "hero = annotate(red, 1s, 2.5s, \"hero shot, wider\")",
    );
    assert!(notes(&mut b).contains("00:01.000-00:02.500 \"hero shot, wider\""));
    eval(
        &mut b,
        "mine = annotate(clipfile, 1s, 2.5s, \"hero shot, wider\")",
    );
    let text = notes(&mut b);
    assert!(
        text.contains("annotations: 1") && !text.contains("source=library"),
        "{text}"
    );
    eval(&mut a, "del(\"hero\")");
    eval(&mut b, "del(\"mine\")");
    assert!(notes(&mut b).contains("annotations: 0"));
}

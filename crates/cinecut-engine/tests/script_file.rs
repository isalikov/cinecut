//! A script kept in a file builds the whole edit: `eval_file` with `replace` runs it on the
//! project with its edit cleared, so re-running a changed script leaves nothing stale, while
//! imported assets and annotations stay.

#![allow(
    clippy::unwrap_used,
    reason = "integration-test helpers fail loudly by design"
)]

mod common;

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts};
use cinecut_media::CancelToken;

#[test]
fn scripts_in_files_rebuild_the_edit_exactly() {
    if !common::ffmpeg_available() {
        return;
    }
    let dir = common::workdir("script-file");
    let mut e = Engine::new(Config {
        fs: FsPolicy::new(std::slice::from_ref(&dir)).unwrap(),
        cache_dir: dir.join(".cache"),
        project: None,
        base_dir: dir.clone(),
    })
    .unwrap();
    let c = CancelToken::new();
    let replace = EvalOpts {
        replace: true,
        ..EvalOpts::default()
    };
    let head =
        "project(fps=30, size=(320,180))\nred = load(\"red.mp4\")\nblue = load(\"blue.mp4\")\n";
    std::fs::write(
        dir.join("edit.cine"),
        format!("{head}a = red | trim(0, 1s)\nb = blue | trim(0, 1s)\nc = red | trim(2s, 3s)\ntimeline(a, b, c)\nt = title(\"Hi\", at=start(b), dur=0.5s)\n"),
    )
    .unwrap();
    let r = e.eval_file("edit.cine", &replace, &c);
    assert!(r.ok, "{}", r.text);
    let r = e.eval(
        "annotate(red, 0, 1s, \"sunny street\")",
        &EvalOpts::default(),
        &c,
    );
    assert!(r.ok, "{}", r.text);
    // The script changes: c and the title are gone, a is longer.
    std::fs::write(
        dir.join("edit.cine"),
        format!("{head}a = red | trim(0, 2s)\nb = blue | trim(0, 1s)\ntimeline(a, b)\n"),
    )
    .unwrap();
    let r = e.eval_file("edit.cine", &replace, &c);
    assert!(r.ok, "{}", r.text);
    let p = e.project();
    assert_eq!(p.clips.keys().cloned().collect::<Vec<_>>(), vec!["a", "b"]);
    assert!(p.titles.is_empty() && p.anchors.is_empty());
    assert_eq!(p.annotations.len(), 1, "annotations stay");
    assert_eq!(p.total_frames(), 90);
    // Without replace the same script keeps what earlier runs left.
    let r = e.eval_file("edit.cine", &EvalOpts::default(), &c);
    assert!(r.ok, "{}", r.text);
    // A file outside the roots is refused like any input.
    let r = e.eval_file("/etc/hosts", &replace, &c);
    assert!(
        !r.ok && r.text.contains("outside the allowed roots"),
        "{}",
        r.text
    );
}

//! The version 2 example of docs/PROJECT_FORMAT.md is a file the engine wrote (with its paths
//! moved to `/abs/demo`): it reads, it is written back with the same content and version, it has
//! no errors, and its drawn assets carry the fingerprints and pictures Cinecut gives them. That
//! the engine writes exactly this file for the script beside it is checked in
//! `cinecut-engine/tests/fx_scripts.rs`.

#![allow(clippy::unwrap_used, reason = "tests fail loudly by design")]

use cinecut_model::project::{Asset, PROJECT_VERSION};
use cinecut_model::{Project, validate};
use serde_json::Value;

const DOC: &str = include_str!("../../../docs/PROJECT_FORMAT.md");
const SECTION: &str = "Version 2: drawings and effects";

/// The text of the ```json block of the section.
fn example() -> String {
    let doc = DOC.replace("\r\n", "\n");
    let start = doc
        .find(&format!("\n## {SECTION}\n"))
        .unwrap_or_else(|| panic!("no section '{SECTION}'"));
    let body = &doc[start + 1..];
    let body = &body[..body[3..].find("\n## ").map_or(body.len(), |i| i + 3)];
    let open = body.find("\n```json\n").expect("a json block") + "\n```json\n".len();
    let close = body[open..]
        .find("\n```")
        .expect("the end of the json block");
    body[open..open + close].to_string()
}

/// Where two JSON values first differ, as a path with both sides.
fn first_difference(path: &str, a: &Value, b: &Value) -> Option<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            keys.into_iter().find_map(|k| {
                let p = format!("{path}.{k}");
                match (x.get(k), y.get(k)) {
                    (Some(u), Some(v)) => first_difference(&p, u, v),
                    (u, v) => Some(format!("{p}: {u:?} / {v:?}")),
                }
            })
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => (x.iter().zip(y))
            .enumerate()
            .find_map(|(i, (u, v))| first_difference(&format!("{path}[{i}]"), u, v)),
        _ => (a != b).then(|| format!("{path}: {a} / {b}")),
    }
}

#[test]
fn the_version_2_example_reads_and_is_written_back_the_same() {
    let text = example();
    let p = Project::from_json(&text).unwrap();
    assert_eq!(p.version, 2);
    assert_eq!(p.format_version(), 2);
    assert_eq!(PROJECT_VERSION, 2);
    let written: Value = serde_json::from_str(&p.to_json()).unwrap();
    let documented: Value = serde_json::from_str(&text).unwrap();
    if let Some(d) = first_difference("", &documented, &written) {
        panic!("the documented project is written back differently (documented / written): {d}");
    }
}

#[test]
fn the_drawn_assets_of_the_example_are_as_cinecut_makes_them() {
    let p = Project::from_json(&example()).unwrap();
    let drawn: Vec<&Asset> = p.assets.values().filter(|a| a.is_drawn()).collect();
    assert_eq!(
        drawn.len(),
        2,
        "an SVG drawing and an effect drawn as a clip"
    );
    assert_eq!(p.counters.drawing, 2);
    for a in drawn {
        let d = a.drawing.as_deref().unwrap().clone();
        let made = Asset::drawn(a.id.clone(), d, a.media.duration, &p.settings);
        assert_eq!(
            a.fingerprint, made.fingerprint,
            "the fingerprint of {}",
            a.id
        );
        assert_eq!(a.media, made.media, "the picture of {}", a.id);
        assert!(a.path.is_empty());
    }
}

#[test]
fn the_version_2_example_has_no_errors() {
    let p = Project::from_json(&example()).unwrap();
    let errors: Vec<String> = validate::validate(&p)
        .iter()
        .filter(|d| d.severity == validate::Severity::Error)
        .map(|d| d.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        p.clips
            .values()
            .any(|c| c.fx.iter().any(|u| u.part.is_some()))
    );
}

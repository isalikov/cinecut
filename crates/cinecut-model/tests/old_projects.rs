//! Projects of earlier versions stay as they are. `data/film-0.5.0.cinecut` was written by 0.5.0
//! (commit d9fcd80) and uses everything that version had; its bytes, its content id, its lint,
//! the state a script run starts from, its exports and the parts of its renders must not change,
//! nor the file of a new project. The FFmpeg arguments of its renders are compared in
//! `cinecut-media/tests/old_projects.rs`.
//!
//! Never record these again to make a test pass: undo histories and caches of existing projects
//! are found by the content id.

use cinecut_model::project::fnv1a64;
use cinecut_model::{Project, edl, fcpxml, otio, plan, validate};

const FILM: &str = include_str!("data/film-0.5.0.cinecut");

fn film() -> (Project, String) {
    // A checkout on Windows may have turned the line ends.
    let text = FILM.replace("\r\n", "\n");
    (Project::from_json(&text).expect("the film reads"), text)
}

#[test]
fn an_old_project_is_written_byte_for_byte() {
    let (p, text) = film();
    let got = p.to_json();
    if got != text {
        let line = text.lines().zip(got.lines()).position(|(a, b)| a != b);
        let n = line.unwrap_or(text.lines().count().min(got.lines().count()));
        panic!(
            "line {}: was {:?}, is {:?}",
            n + 1,
            text.lines().nth(n),
            got.lines().nth(n)
        );
    }
}

#[test]
fn an_old_project_keeps_its_content_id() {
    assert_eq!(film().0.content_id(), "a6943ad7abd608a6");
}

#[test]
fn an_old_project_renders_in_the_same_parts() {
    let p = film().0;
    assert_eq!(
        plan::cache_parts(&p, None, plan::MAX_RENDER_INPUTS).unwrap(),
        vec![(0, 596), (596, 686)]
    );
    assert_eq!(
        plan::parts(&p, None, 12).unwrap(),
        vec![(0, 251), (251, 536), (536, 686)]
    );
}

#[test]
fn an_old_project_gets_the_same_lint() {
    let p = film().0;
    let got: Vec<String> = validate::validate(&p)
        .iter()
        .map(|d| {
            let (a, b) = d.range.map_or((-1, -1), |(a, b)| (a.0, b.0));
            format!("{} {} {} {a}..{b}", d.severity.tag(), d.code, d.object)
        })
        .collect();
    assert_eq!(
        got,
        [
            "WARN OVERLAY_OUTSIDE_FRAME mark 706305600..3178375200",
            "INFO NO_AUDIO s1 3649245600..4496812320",
            "INFO VFR_SOURCE s2 4496812320..5556270720",
            "INFO GAP item1 5556270720..5909423520",
            "INFO VFR_SOURCE slow 8452123680..11277346080",
        ]
    );
}

#[test]
fn an_old_project_starts_a_script_run_from_the_same_state() {
    assert_eq!(film().0.without_edit().content_id(), "293836b0af15b988");
}

#[test]
fn a_new_project_is_written_as_before() {
    let p = Project::new("new");
    assert_eq!(p.content_id(), "a623215538e6d7a4");
    assert!(p.to_json().contains("\n  \"version\": 1,\n"));
    let back = Project::from_json(&p.to_json()).unwrap();
    assert_eq!(back.to_json(), p.to_json());
}

#[test]
fn an_old_project_exports_the_same_documents() {
    let p = film().0;
    let id = |text: String| (text.len(), format!("{:016x}", fnv1a64(text.as_bytes())));
    assert_eq!(id(edl::to_edl(&p)), (2_020, "80360a5cff43c7d8".into()));
    assert_eq!(
        id(fcpxml::to_fcpxml(&p)),
        (4_418, "00d63dbad6eb4e80".into())
    );
    assert_eq!(
        id(otio::to_otio(&p).to_string()),
        (18_821, "d55dc8d3f8a594af".into())
    );
}

use super::*;
use crate::fx::{Bound, FxError, LayerKind, TextMeasure};
use cinecut_model::effect::{DrawingSource, EffectPart};
use cinecut_model::fx::{FxValue, ImageFile};
use cinecut_model::project::{
    Asset, AudioInfo, Item, MediaInfo, PlacedKind, Scalar, TrackKind, TransitionKind, VideoInfo,
};
use cinecut_model::text::{FaceChoice, FontFile};
use cinecut_model::time::{Rate, Time};
use cinecut_model::validate;
use std::collections::BTreeMap;

struct FakeHost {
    imports: usize,
    analyzed: bool,
}

impl FakeHost {
    fn new() -> Self {
        FakeHost {
            imports: 0,
            analyzed: true,
        }
    }
}

fn media(secs: i64) -> MediaInfo {
    MediaInfo {
        container: "mp4".into(),
        duration: Time::from_secs(secs),
        start: Time::ZERO,
        size_bytes: 10,
        bit_rate: None,
        video: Some(VideoInfo {
            codec: "h264".into(),
            width: 1280,
            height: 720,
            display_width: 1280,
            display_height: 720,
            rotation: 0,
            rate: Rate::fps(30),
            vfr: false,
            duration: Some(Time::from_secs(secs)),
            frames: Some(secs as u64 * 30),
            pix_fmt: None,
            color_space: None,
            color_transfer: None,
            color_primaries: None,
            color_range: None,
        }),
        audio: Some(AudioInfo {
            codec: "aac".into(),
            sample_rate: 48000,
            channels: 2,
            layout: None,
            duration: None,
        }),
        audio_streams: 1,
    }
}

impl Host for FakeHost {
    fn import(&mut self, path: &str) -> Result<Asset, String> {
        if path.contains("missing") {
            return Err(format!("cannot open '{path}': no such file"));
        }
        self.imports += 1;
        let secs = if path.contains("long") { 120 } else { 20 };
        let mut media = media(secs);
        if path.contains("song") {
            // Audio only, 30 s; the audio stream is a little shorter than the container.
            media.video = None;
            media.duration = Time::from_secs(30);
            if let Some(a) = media.audio.as_mut() {
                a.duration = Some(Time::parse_secs("29.9").unwrap());
            }
        }
        if path.contains("silent") {
            media.audio = None;
            media.audio_streams = 0;
        }
        Ok(Asset {
            id: String::new(),
            path: format!("/media/{path}"),
            fingerprint: format!("fp-{path}"),
            media,
            drawing: None,
        })
    }

    fn transcript(&mut self, asset: &Asset) -> Option<cinecut_model::transcript::Transcript> {
        use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript, Word};
        if !self.analyzed || !asset.path.contains("talk") {
            return None;
        }
        let w = |a: &str, b: &str, t: &str| Word {
            start: Time::parse_secs(a).unwrap(),
            end: Time::parse_secs(b).unwrap(),
            text: t.into(),
            conf: Some(0.9),
        };
        Some(Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: "fake 1.0".into(),
            language: Some("en".into()),
            regions: vec![],
            words: vec![
                w("1", "1.4", "The"),
                w("1.4", "1.9", "lazy"),
                w("1.9", "2.5", "dog,"),
                w("8", "8.5", "a"),
                w("8.5", "9", "lazy"),
                w("9", "9.6", "dog."),
            ],
        })
    }

    fn read_subtitles(&mut self, path: &str) -> Result<(String, String), String> {
        match path {
            "subs.srt" => Ok((
                "/media/subs.srt".into(),
                "1\n00:00:01,000 --> 00:00:02,500\nHello\n\n2\n00:00:03,000 --> 00:00:04,000\nWorld\n".into(),
            )),
            _ => Err(format!("cannot read '{path}'")),
        }
    }

    fn beats(&mut self, asset: &Asset) -> Option<Vec<Time>> {
        // Songs have a beat every half second from 0.25 s once analyzed.
        (self.analyzed && asset.path.contains("song"))
            .then(|| (0..40).map(|k| Time::from_millis(250 + 500 * k)).collect())
    }

    fn read_font(&mut self, path: &str, face: Option<&FaceChoice>) -> Result<FontFile, String> {
        let (index, name) = match (path, face) {
            ("one.ttf", None) => (0, "One Regular"),
            ("many.ttc", Some(FaceChoice::Index(2))) => (2, "Many Medium"),
            ("many.ttc", Some(FaceChoice::Name(n))) if n == "Medium" => (2, "Many Medium"),
            _ => return Err(format!("cannot use font '{path}' face {face:?}")),
        };
        Ok(FontFile {
            path: format!("/media/{path}"),
            fingerprint: format!("fp-{path}"),
            face: index,
            name: name.into(),
        })
    }

    fn read_lut(&mut self, path: &str) -> Result<(String, String), String> {
        match path {
            "look.cube" => Ok(("/media/look.cube".into(), "fp-look".into())),
            _ => Err(format!("cannot read LUT '{path}'")),
        }
    }

    fn read_text(&mut self, path: &str, kind: TextFile) -> Result<String, String> {
        let ext = path.rsplit('.').next().unwrap_or("");
        if !kind.extensions().contains(&ext) {
            return Err(format!("'{path}' is not a .{} file", kind.extensions()[0]));
        }
        TEXTS
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, t)| t.to_string())
            .ok_or_else(|| format!("cannot read '{path}': no such file"))
    }

    fn read_image(&mut self, path: &str) -> Result<ImageFile, String> {
        match path {
            "logo.png" | "packs/logo.png" => Ok(ImageFile {
                path: format!("/media/{path}"),
                fingerprint: format!("fp-{path}"),
                width: 64,
                height: 32,
            }),
            _ => Err(format!("cannot read the image '{path}'")),
        }
    }

    /// Computes the frame; a `<script>` element stands for what the renderer refuses.
    fn check_frame(&mut self, fx: &Bound, at: Time) -> Result<(), FxError> {
        for layer in fx.frame(at, &Mono)? {
            if let LayerKind::Drawing(d) = &layer.kind
                && let Some(i) = d.svg.find("<script")
            {
                return Err(FxError::new(
                    d.locate(i),
                    "the element <script> cannot be drawn",
                ));
            }
        }
        Ok(())
    }

    fn shots(&mut self, _asset: &Asset) -> Option<Vec<(Time, Time)>> {
        self.analyzed.then(|| {
            vec![
                (Time::ZERO, Time::from_secs(4)),
                (Time::from_secs(4), Time::parse_secs("9.5").unwrap()),
                (Time::parse_secs("9.5").unwrap(), Time::from_secs(20)),
            ]
        })
    }
}

/// Half the size per character.
struct Mono;

impl TextMeasure for Mono {
    fn width(&self, text: &str, size: f64, _: u16, _: Option<&FontFile>) -> Result<f64, String> {
        Ok(text.chars().count() as f64 * size * 0.5)
    }
}

/// Files the fake host can read.
const TEXTS: &[(&str, &str)] = &[
    (
        "cards/title.svg",
        "<svg>\n  <text>{title}</text>\n  <image href=\"{image(\"logo.png\")}\"/>\n</svg>",
    ),
    ("cards/bad.svg", "<svg>\n  <text>{titl}</text>\n</svg>"),
    (
        "packs/news.cine",
        "# News graphics\neffect strap(name=\"\") {\n  draw(\"cards/lower.svg\", who=name)\n}\n\neffect tint(k=0.5) {\n  picture | grade(saturation=k)\n}\n",
    ),
    (
        "packs/cards/lower.svg",
        "<svg><text>{upper(who)}</text>{image(\"logo.png\")}</svg>",
    ),
    ("packs/bad.cine", "effect a() { picture }\nx = 1\n"),
    ("packs/nested.cine", "import(\"packs/news.cine\")\n"),
    (
        "packs/broken.cine",
        "effect a() {\n  picture | opacity(\n}\n",
    ),
    (
        "packs/wrong.cine",
        "\n\neffect wobble() {\n  picture | opacity(nope)\n}\n",
    ),
];

fn run(src: &str) -> Result<Outcome, String> {
    eval_source(&Project::new("t"), src, &mut FakeHost::new())
}

const TRAVEL: &str = r#"
project("Travel", fps=30, size=(1280,720))
city = load("city.mp4")
sea = load("sea.mp4")
intro = city
  | trim(12.4s, 17.4s)
  | fade_in(0.5s)
outro = sea | trim(8s, dur=8s) | fade_out(1.5s) | volume(-3db)
timeline(intro, gap(1s), outro)
"#;

#[test]
fn travel_example_builds_a_timeline() {
    let out = run(TRAVEL).unwrap();
    let p = &out.project;
    assert_eq!(p.name, "Travel");
    assert_eq!((p.settings.width, p.settings.height), (1280, 720));
    assert_eq!(p.assets.len(), 2);
    let intro = &p.clips["intro"];
    assert_eq!(intro.src_in, Time::parse_secs("12.4").unwrap());
    assert_eq!(intro.src_out, Time::parse_secs("17.4").unwrap());
    assert_eq!(intro.fade_in, Time::from_millis(500));
    let outro = &p.clips["outro"];
    assert_eq!(
        (outro.src_in, outro.src_out),
        (Time::from_secs(8), Time::from_secs(16))
    );
    assert_eq!(outro.gain_db, -3.0);
    assert_eq!(p.total_frames(), 150 + 30 + 240);
    assert!(!validate::has_errors(&validate::validate(p)));
}

#[test]
fn reassignment_updates_clip_in_place() {
    let base = run(TRAVEL).unwrap().project;
    let out = eval_source(&base, "intro = city | trim(13s, 16s)", &mut FakeHost::new()).unwrap();
    let p = out.project;
    assert_eq!(p.clips["intro"].src_in, Time::from_secs(13));
    assert_eq!(
        p.main_track().items[0],
        Item::Clip {
            clip: "intro".into()
        },
        "timeline keeps the stable id"
    );
    assert_eq!(p.total_frames(), 90 + 30 + 240);
    let d = cinecut_model::diff::diff(&base, &p);
    assert_eq!(d, vec!["~intro"]);
}

#[test]
fn rerunning_a_script_is_idempotent() {
    let first = run(TRAVEL).unwrap().project;
    let mut host = FakeHost::new();
    let second = eval_source(&first, TRAVEL, &mut host).unwrap().project;
    assert_eq!(first, second);
}

#[test]
fn clip_relative_trim_and_inline_clips() {
    let out = run("a = load(\"a.mp4\")\nc = a | trim(2s, 10s)\nd = c | trim(1s, 3s)\ntimeline(d, a | trim(0, 1) | mute, a)").unwrap();
    let p = out.project;
    assert_eq!(
        (p.clips["d"].src_in, p.clips["d"].src_out),
        (Time::from_secs(3), Time::from_secs(5))
    );
    let items = &p.main_track().items;
    assert_eq!(items.len(), 3);
    let Item::Clip { clip } = &items[1] else {
        panic!()
    };
    assert!(clip.starts_with("clip_"));
    assert!(p.clips[clip].mute);
    let Item::Clip { clip: whole } = &items[2] else {
        panic!()
    };
    assert_eq!(p.clips[whole].src_out, Time::from_secs(20));
}

#[test]
fn clock_frames_and_arithmetic() {
    let out = run("a = load(\"a.mp4\")\nt0 = 00:12.5\nc = a | trim(t0, t0 + 45f)\nd = a | trim(1:00:00 - 59:50, dur=2 * 500ms)").unwrap();
    let p = out.project;
    assert_eq!(p.clips["c"].src_in, Time::parse_secs("12.5").unwrap());
    assert_eq!(p.clips["c"].src_out, Time::parse_secs("14").unwrap());
    assert_eq!(p.clips["d"].src_in, Time::from_secs(10));
    assert_eq!(p.clips["d"].src_out, Time::from_secs(11));
    assert_eq!(
        p.values["t0"],
        Scalar::Time(Time::parse_secs("12.5").unwrap())
    );
}

#[test]
fn edits_insert_remove_append() {
    let base = run(TRAVEL).unwrap().project;
    let src = "mid = city | trim(1s, 2s)\ninsert(mid, after=intro)\nremove(outro)\nappend(gap(2s))\nremove(2)";
    let p = eval_source(&base, src, &mut FakeHost::new())
        .unwrap()
        .project;
    let ids: Vec<String> = p
        .main_track()
        .items
        .iter()
        .map(|i| match i {
            Item::Clip { clip } => clip.clone(),
            Item::Gap { duration } => format!("gap {duration}"),
            Item::Placed { clip, at } => format!("{clip}@{at}"),
            Item::Transition { duration, .. } => format!("dissolve {duration}"),
            Item::Title { title, at } => format!("title {title}@{at}"),
            Item::Sequence { sequence } => format!("sequence {sequence}"),
        })
        .collect();
    assert_eq!(ids, vec!["intro", "gap 1s", "gap 2s"]);
    assert!(
        p.clips.contains_key("outro"),
        "remove keeps the clip in the library"
    );
    let p2 = eval_source(&p, "del(intro)", &mut FakeHost::new())
        .unwrap()
        .project;
    assert!(!p2.clips.contains_key("intro"));
    assert_eq!(p2.main_track().items.len(), 2);
}

#[test]
fn shots_select_indexed_ranges() {
    let out = run("a = load(\"a.mp4\")\nc = a | shot(2)\nshots(a)").unwrap();
    let c = &out.project.clips["c"];
    assert_eq!(
        (c.src_in, c.src_out),
        (Time::from_secs(4), Time::parse_secs("9.5").unwrap())
    );
    assert!(
        out.notes[0].starts_with("shots(a) = 3 [#1 00:00.000-00:04.000"),
        "{:?}",
        out.notes
    );
    let mut host = FakeHost {
        imports: 0,
        analyzed: false,
    };
    let err = eval_source(
        &Project::new("t"),
        "a = load(\"a.mp4\")\nc = a | shot(1)",
        &mut host,
    )
    .unwrap_err();
    assert!(err.contains("no shot index yet"), "{err}");
    let err = run("a = load(\"a.mp4\")\nc = a | shot(9)").unwrap_err();
    assert!(err.contains("has 3 shots"), "{err}");
}

#[test]
fn annotations() {
    let out = run("a = load(\"a.mp4\")\nbest = annotate(a, 2s, 5s, \"subject enters\", tags=[\"Action\"], confidence=0.9, evidence=[3s])\nc = a | trim(6s, 8s)\nannotate(c, \"b-roll\")").unwrap();
    let p = out.project;
    let best = &p.annotations["best"];
    assert_eq!(
        (best.start, best.end),
        (Time::from_secs(2), Time::from_secs(5))
    );
    assert_eq!(best.tags, vec!["action"]);
    assert_eq!(best.method, "agent");
    assert_eq!(best.confidence, Some(0.9));
    let other = p.annotations.values().find(|n| n.id != "best").unwrap();
    assert_eq!(
        (other.start, other.end),
        (Time::from_secs(6), Time::from_secs(8))
    );
    assert!(
        run("a = load(\"a.mp4\")\nannotate(a, 2s, 50s, \"x\")")
            .unwrap_err()
            .contains("must lie within")
    );
    assert!(
        run("a = load(\"a.mp4\")\nannotate(a, 2s, 3s, \"x\", confidence=2)")
            .unwrap_err()
            .contains("0..1")
    );
}

#[test]
fn helpful_errors() {
    let e = run("a = load(\"a.mp4\")\nc = a | trimm(1s, 2s)").unwrap_err();
    assert!(
        e.contains("line 2:9") && e.contains("did you mean 'trim'"),
        "{e}"
    );
    let e = run("a = load(\"a.mp4\")\nc = a | trim(1s, 2s, foo=1)").unwrap_err();
    assert!(e.contains("no argument 'foo'"), "{e}");
    let e = run("a = load(\"a.mp4\")\nc = a | trim(5s, 30s)").unwrap_err();
    assert!(e.contains("outside the source"), "{e}");
    let e = run("a = load(\"a.mp4\")\nc = a | trim(5s, 3s)").unwrap_err();
    assert!(e.contains("must be after"), "{e}");
    let e = run("c = ctiy | trim(1s, 2s)\n").unwrap_err();
    assert!(e.contains("unknown name 'ctiy'"), "{e}");
    let e = run("x = load(\"missing.mp4\")").unwrap_err();
    assert!(e.contains("no such file") && e.contains("line 1:10"), "{e}");
    let e = run("trim = 3").unwrap_err();
    assert!(e.contains("built-in"), "{e}");
    let e = run("a = load(\"a.mp4\")\nc = a | trim(1.5f, 3s)").unwrap_err();
    assert!(e.contains("whole numbers"), "{e}");
    let e = run("a = load(\"a.mp4\")\nc = a | trim(1q, 3s)").unwrap_err();
    assert!(e.contains("unknown unit 'q'"), "{e}");
    let e = run("timeline(1s)").unwrap_err();
    assert!(e.contains("timeline items must be"), "{e}");
    let e = run("a = load(\"a.mp4\")\nb = a").unwrap_err();
    assert!(e.contains("already has a name"), "{e}");
    let e = run("x = 1s / 0").unwrap_err();
    assert!(e.contains("division by zero"), "{e}");
}

#[test]
fn dedupes_imports_by_path() {
    let mut host = FakeHost::new();
    let out = eval_source(
        &Project::new("t"),
        "a = load(\"a.mp4\")\ntimeline(load(\"a.mp4\"))",
        &mut host,
    )
    .unwrap();
    assert_eq!(out.project.assets.len(), 1);
}

#[test]
fn notes_for_queries() {
    let out = run("a = load(\"long.mp4\")\ndur(a)\ndur()").unwrap();
    assert_eq!(out.notes, vec!["dur = 120s", "dur = 0s"]);
}

#[test]
fn spec_is_compact() {
    // Keep the always-on reference small; detail lives in topics.
    assert!(SPEC.len() < 1700, "SPEC is {} bytes", SPEC.len());
    for t in TOPICS {
        assert!(topic(t).is_some());
    }
}

#[test]
fn parse_time_arguments() {
    let fps = Rate::fps(25);
    assert_eq!(
        parse_time("12.4s", fps).unwrap(),
        Time::parse_secs("12.4").unwrap()
    );
    assert_eq!(
        parse_time("12.4", fps).unwrap(),
        Time::parse_secs("12.4").unwrap()
    );
    assert_eq!(parse_time("250ms", fps).unwrap(), Time::from_millis(250));
    assert_eq!(parse_time("50f", fps).unwrap(), Time::from_secs(2));
    assert_eq!(parse_time("1.5min", fps).unwrap(), Time::from_secs(90));
    assert_eq!(
        parse_time("01:15.500", fps).unwrap(),
        Time::parse_secs("75.5").unwrap()
    );
    assert!(parse_time("1.5f", fps).is_err());
    assert!(parse_time("3q", fps).is_err());
}

const BED: &str = r#"
project(fps=30, size=(1280,720))
city = load("city.mp4")
song = load("song.m4a")
timeline(city | trim(0, 10s))
bed = music(song | trim(5s, 20s), at=2s, fade_out=2s)
"#;

fn codes(p: &Project) -> Vec<String> {
    validate::validate(p).into_iter().map(|d| d.code).collect()
}

#[test]
fn music_places_a_bed_on_a2() {
    let out = run(BED).unwrap();
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    let p = out.project;
    let a2 = p.audio_track().unwrap();
    assert_eq!((a2.id.as_str(), a2.kind), ("A2", TrackKind::Audio));
    assert_eq!(
        a2.items,
        vec![Item::Placed {
            clip: "bed".into(),
            at: Time::from_secs(2)
        }]
    );
    let bed = &p.clips["bed"];
    assert_eq!(
        (bed.src_in, bed.src_out),
        (Time::from_secs(5), Time::from_secs(20))
    );
    assert_eq!((bed.gain_db, bed.fade_out), (-18.0, Time::from_secs(2)));
    assert_eq!(p.total_frames(), 300, "music does not change the V1 length");
    // 2 s + 15 s runs past the 10 s timeline: an info, not an error.
    assert_eq!(codes(&p), vec!["AUDIO_PAST_END"]);

    // Re-running the named statement updates the clip and its position in place.
    let mut host = FakeHost::new();
    let moved = eval_source(
        &p,
        "bed = music(song | trim(5s, 10s), at=1s, volume=-12db)",
        &mut host,
    )
    .unwrap()
    .project;
    assert_eq!(
        moved.audio_track().unwrap().items,
        vec![Item::Placed {
            clip: "bed".into(),
            at: Time::from_secs(1)
        }]
    );
    assert_eq!(moved.clips["bed"].gain_db, -12.0);
    assert_eq!(
        cinecut_model::diff::diff(&p, &moved),
        vec!["~bed", "~timeline"]
    );
    assert!(codes(&moved).is_empty());

    // A whole asset uses its audio duration; a clip keeps its own volume(); items sort by time.
    let two = eval_source(
        &moved,
        "sting = music(song | trim(0, 1s) | volume(-3db), at=7s)\nall = music(song, at=8s)",
        &mut host,
    )
    .unwrap()
    .project;
    assert_eq!(two.clips["sting"].gain_db, -3.0);
    assert_eq!(two.clips["all"].src_out, Time::parse_secs("29.9").unwrap());
    let order: Vec<&str> = two
        .audio_track()
        .unwrap()
        .items
        .iter()
        .map(|i| match i {
            Item::Placed { clip, .. } => clip.as_str(),
            _ => "?",
        })
        .collect();
    assert_eq!(order, vec!["bed", "sting", "all"]);
    // Overlapping items are a validation error.
    let overlap = eval_source(&two, "x = music(song | trim(0, 3s), at=6s)", &mut host)
        .unwrap()
        .project;
    assert!(codes(&overlap).contains(&"AUDIO_OVERLAP".to_string()));

    // remove_music keeps the clip; removing the last item drops the empty track again.
    let removed = eval_source(&moved, "remove_music(bed)", &mut host)
        .unwrap()
        .project;
    assert!(removed.audio_track().is_none());
    assert!(removed.clips.contains_key("bed"));
    assert_eq!(
        removed.timeline,
        run(BED
            .replace("bed = music", "bed = ")
            .replace(", at=2s, fade_out=2s", "")
            .as_str())
        .unwrap()
        .project
        .timeline
    );
    let cleared = eval_source(&two, "remove_music()", &mut host)
        .unwrap()
        .project;
    assert!(cleared.audio_track().is_none());
    // del removes the clip and its placement.
    let deleted = eval_source(&moved, "del(\"bed\")", &mut host)
        .unwrap()
        .project;
    assert!(deleted.audio_track().is_none() && !deleted.clips.contains_key("bed"));
}

#[test]
fn music_errors() {
    let base = run(BED).unwrap().project;
    let mut host = FakeHost::new();
    let mut err = |src: &str| eval_source(&base, src, &mut host).unwrap_err();
    assert!(err("x = music(song) | volume(-6db)").contains("pipe the source instead"));
    assert!(err("x = music(song, at=-1s)").contains("must not be negative"));
    assert!(err("x = music(song, fade_in=-1s)").contains("must not be negative"));
    assert!(err("x = music(2s)").contains("takes an asset or clip"));
    assert!(err("remove_music(city)").contains("takes a named music clip"));
    assert!(
        err("c = city | trim(0, 1s)\nremove_music(c)").contains("'c' is not on an audio track")
    );
    assert!(err("music = 3").contains("built-in name"));
    // A source without audio is rejected by validation (strict eval rolls it back).
    let silent = eval_source(&base, "s = load(\"silent.mp4\")\nx = music(s)", &mut host)
        .unwrap()
        .project;
    assert!(codes(&silent).contains(&"NO_AUDIO_STREAM".to_string()));
}

fn v1(p: &Project) -> Vec<String> {
    p.main_track()
        .items
        .iter()
        .map(|i| match i {
            Item::Clip { clip } => clip.clone(),
            Item::Gap { duration } => format!("gap {duration}"),
            Item::Placed { clip, .. } => format!("placed {clip}"),
            Item::Transition { duration, .. } => format!("dissolve {duration}"),
            Item::Title { title, at } => format!("title {title}@{at}"),
            Item::Sequence { sequence } => format!("sequence {sequence}"),
        })
        .collect()
}

#[test]
fn dissolves_between_clips() {
    let src = r#"
project(fps=30, size=(1280,720))
city = load("city.mp4")
a = city | trim(0, 2s)
b = city | trim(5s, 7s)
c = city | trim(10s, 12s)
timeline(a, dissolve(0.5s), b)
append(dissolve(10f), c)
"#;
    let p = run(src).unwrap().project;
    assert_eq!(
        v1(&p),
        vec!["a", "dissolve 0.5s", "b", "dissolve 0.333s", "c"]
    );
    assert_eq!(p.total_frames(), 180 - 15 - 10);
    assert!(!validate::has_errors(&validate::validate(&p)));
    let mut host = FakeHost::new();
    // insert() places a dissolve at a cut; remove() and del() take adjacent dissolves along.
    let q = eval_source(&p, "remove(b)", &mut host).unwrap().project;
    assert_eq!(v1(&q), vec!["a", "c"]);
    let q = eval_source(&p, "remove(4)", &mut host).unwrap().project;
    assert_eq!(v1(&q), vec!["a", "dissolve 0.5s", "b", "c"]);
    let q = eval_source(&q, "insert(dissolve(1s), after=b)", &mut host)
        .unwrap()
        .project;
    assert_eq!(v1(&q), vec!["a", "dissolve 0.5s", "b", "dissolve 1s", "c"]);
    let q = eval_source(&p, "del(\"a\")", &mut host).unwrap().project;
    assert_eq!(v1(&q), vec!["b", "dissolve 0.333s", "c"]);
    // Errors.
    let mut err = |src: &str| eval_source(&p, src, &mut host).unwrap_err();
    assert!(err("x = dissolve(1s)").contains("can only be used inside timeline()"));
    assert!(err("timeline(a, dissolve(0s), b)").contains("dissolve duration must be positive"));
    assert!(err("timeline(a, dissolve(\"x\"), b)").contains("dissolve duration must be a time"));
    // Placement problems are validation errors.
    let bad = eval_source(
        &p,
        "timeline(dissolve(1s), a, gap(1s), dissolve(1s), b)",
        &mut host,
    )
    .unwrap()
    .project;
    let codes: Vec<String> = validate::validate(&bad)
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert_eq!(
        codes.iter().filter(|c| *c == "BAD_TRANSITION").count(),
        2,
        "{codes:?}"
    );
}

#[test]
fn loudness_target() {
    let p = run("project(loudness=-14)").unwrap().project;
    assert_eq!(p.settings.loudness, Some(-14.0));
    assert!(
        validate::validate(&p)
            .iter()
            .all(|d| d.code != "BAD_LOUDNESS")
    );
    let off = eval_source(&p, "project(loudness=false)", &mut FakeHost::new())
        .unwrap()
        .project;
    assert_eq!(off.settings.loudness, None);
    assert!(
        !off.to_json().contains("loudness"),
        "unset targets are not written"
    );
    let loud = run("project(loudness=0)").unwrap().project;
    assert!(
        validate::validate(&loud)
            .iter()
            .any(|d| d.code == "BAD_LOUDNESS")
    );
    assert!(
        run("project(loudness=\"-14\")")
            .unwrap_err()
            .contains("loudness (LUFS")
    );
}

#[test]
fn phrase_selects_spoken_words() {
    let base = run("talk = load(\"talk.mp4\")\nother = load(\"other.mp4\")")
        .unwrap()
        .project;
    let mut host = FakeHost::new();
    let mut ev = |src: &str| eval_source(&base, src, &mut host);
    let p = ev("c = talk | phrase(\"Lazy DOG\", n=2)").unwrap().project;
    let c = &p.clips["c"];
    assert_eq!(
        (c.src_in, c.src_out),
        (
            Time::parse_secs("8.5").unwrap(),
            Time::parse_secs("9.6").unwrap()
        )
    );
    let p = ev("c = talk | phrase(\"the lazy\", pad=0.25s)")
        .unwrap()
        .project;
    let c = &p.clips["c"];
    assert_eq!(
        (c.src_in, c.src_out),
        (
            Time::parse_secs("0.75").unwrap(),
            Time::parse_secs("2.15").unwrap()
        )
    );
    // On a clip: only its range is searched; its volume is kept.
    let p = ev("w = talk | trim(7s, 10s) | volume(-6db)\nc = w | phrase(\"lazy dog\")")
        .unwrap()
        .project;
    let c = &p.clips["c"];
    assert_eq!(c.src_in, Time::parse_secs("8.5").unwrap());
    assert_eq!(c.gain_db, -6.0);
    // Errors: ambiguous, not found, out of n, not transcribed.
    let e = ev("c = talk | phrase(\"lazy dog\")").unwrap_err();
    assert!(
        e.contains("occurs 2 times") && e.contains("00:01.400, 00:08.500") && e.contains("n="),
        "{e}"
    );
    assert!(
        ev("c = talk | phrase(\"cat\")")
            .unwrap_err()
            .contains("is not in the transcript of 'talk' (by fake 1.0)")
    );
    assert!(
        ev("c = talk | trim(0, 5s) | phrase(\"a lazy\")")
            .unwrap_err()
            .contains("is not in the clip")
    );
    assert!(
        ev("c = talk | phrase(\"dog\", n=3)")
            .unwrap_err()
            .contains("n must be 1..2")
    );
    assert!(
        ev("c = other | phrase(\"dog\")")
            .unwrap_err()
            .contains("'other' has no transcript yet")
    );
    assert!(
        ev("c = 3s | phrase(\"dog\")")
            .unwrap_err()
            .contains("needs an asset or clip")
    );
}

#[test]
fn titles_on_t1() {
    use cinecut_model::project::{TEXT_TRACK, TitlePos};
    let src = "project(fps=30)\nhello = title(\"Hello\", at=1s, dur=2s, pos=\"bottom\", size=0.08, color=\"#ffd60a\", bg=\"#00000080\", fade=0.25s)\ntitle(\"Corner\", pos=(0.1, 0.9))";
    let out = run(src).unwrap();
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    let p = out.project;
    let t = &p.titles["hello"];
    assert_eq!(
        (t.pos, t.style.size, t.style.color, t.style.bg),
        (
            TitlePos::Bottom,
            0.08,
            [255, 214, 10, 255],
            Some([0, 0, 0, 128])
        )
    );
    assert_eq!(
        (t.dur, t.fade_in, t.fade_out),
        (
            Time::from_secs(2),
            Time::from_millis(250),
            Time::from_millis(250)
        )
    );
    let corner = &p.titles["title_1"];
    assert_eq!(
        (corner.pos, corner.dur, corner.style.size),
        (TitlePos::At { x: 0.1, y: 0.9 }, Time::from_secs(3), 0.07)
    );
    let track = p
        .timeline
        .tracks
        .iter()
        .find(|t| t.id == TEXT_TRACK)
        .unwrap();
    assert_eq!(track.items.len(), 2);
    assert_eq!(
        p.title_layout()
            .iter()
            .map(|x| (x.title.as_str(), x.start))
            .collect::<Vec<_>>(),
        vec![("title_1", 0), ("hello", 30)]
    );
    // Re-running a named title updates it in place; remove/del take it off T1.
    let mut host = FakeHost::new();
    let q = eval_source(&p, "hello = title(\"Hi\", at=2s)", &mut host)
        .unwrap()
        .project;
    assert_eq!(q.titles["hello"].text, "Hi");
    assert_eq!(
        q.title_layout()
            .iter()
            .find(|x| x.title == "hello")
            .unwrap()
            .start,
        60
    );
    assert_eq!(
        cinecut_model::diff::diff(&p, &q),
        vec!["~hello", "~timeline"]
    );
    let q = eval_source(
        &p,
        "remove_title(hello)\nremove_title(\"title_1\")",
        &mut host,
    )
    .unwrap()
    .project;
    assert!(
        q.timeline.tracks.iter().all(|t| t.id != TEXT_TRACK),
        "empty T1 is dropped"
    );
    assert!(q.titles.contains_key("hello"), "the title stays");
    let q = eval_source(&p, "del(\"hello\")", &mut host)
        .unwrap()
        .project;
    assert!(!q.titles.contains_key("hello") && q.title_layout().len() == 1);
    // Errors.
    let mut err = |src: &str| eval_source(&p, src, &mut host).unwrap_err();
    assert!(err("x = title(\"a\", pos=\"left\")").contains("pos must be"));
    assert!(err("x = title(\"a\", color=\"#12\")").contains("invalid color"));
    assert!(err("x = title(\"a\", at=-1s)").contains("must not be negative"));
    assert!(err("x = title(3)").contains("title text must be a string"));
    assert!(err("remove_title(\"nope\")").contains("is not on T1"));
    assert!(err("title = 1").contains("built-in name"));
    assert_eq!(
        eval::parse_color("#11223344").unwrap(),
        [0x11, 0x22, 0x33, 0x44]
    );
    assert_eq!(eval::parse_color("White").unwrap(), [255, 255, 255, 255]);
}

#[test]
fn subtitles_from_files_and_transcripts() {
    use cinecut_model::subtitle::SubtitleSource;
    let p = run("subtitles(\"subs.srt\", offset=0.5s, burn=false)")
        .unwrap()
        .project;
    let st = p.subtitles.as_ref().unwrap();
    assert_eq!(
        st.source,
        SubtitleSource::File {
            path: "/media/subs.srt".into(),
            offset: Time::from_millis(500)
        }
    );
    assert!(!st.burn);
    assert_eq!(
        st.cues
            .iter()
            .map(|c| (c.start, c.end, c.text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (Time::from_millis(1500), Time::from_secs(3), "Hello"),
            (Time::from_millis(3500), Time::from_millis(4500), "World")
        ]
    );
    // From a transcript: the words of the V1 clips, at their timeline times.
    let src =
        "talk = load(\"talk.mp4\")\nc = talk | trim(8s, 10s)\ntimeline(c)\nsubtitles(from=talk)";
    let p = run(src).unwrap().project;
    let st = p.subtitles.as_ref().unwrap();
    assert_eq!(
        st.source,
        SubtitleSource::Transcripts {
            assets: vec!["talk".into()]
        }
    );
    assert_eq!(
        st.cues
            .iter()
            .map(|c| (c.start, c.end, c.text.as_str()))
            .collect::<Vec<_>>(),
        vec![(Time::ZERO, Time::parse_secs("1.6").unwrap(), "a lazy dog.")]
    );
    // They follow the cut: a re-trim in a later eval rebuilds them.
    let mut host = FakeHost::new();
    let q = eval_source(&p, "c = talk | trim(7s, 10s)", &mut host)
        .unwrap()
        .project;
    assert_eq!(
        q.subtitles.as_ref().unwrap().cues[0].start,
        Time::from_secs(1)
    );
    let q = eval_source(&p, "remove_subtitles()", &mut host)
        .unwrap()
        .project;
    assert!(q.subtitles.is_none());
    assert_eq!(cinecut_model::diff::diff(&p, &q), vec!["-subtitles"]);
    // Errors.
    let mut err = |s: &str| eval_source(&p, s, &mut host).unwrap_err();
    assert!(err("subtitles()").contains("needs a file"));
    assert!(err("subtitles(\"subs.srt\", from=talk)").contains("not both"));
    assert!(err("subtitles(\"other.srt\")").contains("cannot read"));
    assert!(err("o = load(\"other.mp4\")\nsubtitles(from=o)").contains("no transcript yet"));
    assert!(err("subtitles(from=3)").contains("from= takes an asset"));
    assert!(err("subtitles(\"subs.srt\", pos=\"left\")").contains("pos must be"));
}

const PIP: &str = r#"
project(fps=30, size=(1280,720))
city = load("city.mp4")
sea = load("sea.mp4")
timeline(city | trim(0, 10s))
pip = place(sea | trim(2s, 5s) | transform(scale=0.4, pos=(0.75, 0.25), opacity=80%) | mute, at=1s)
"#;

fn overlay_items(p: &Project, track: &str) -> Vec<(String, Time)> {
    p.timeline
        .tracks
        .iter()
        .filter(|t| t.id == track)
        .flat_map(|t| t.items.iter())
        .filter_map(|i| match i {
            Item::Placed { clip, at } => Some((clip.clone(), *at)),
            _ => None,
        })
        .collect()
}

#[test]
fn place_and_transform_overlays() {
    let out = run(PIP).unwrap();
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    let p = out.project;
    assert_eq!(
        overlay_items(&p, "V2"),
        vec![("pip".to_string(), Time::from_secs(1))]
    );
    let pip = &p.clips["pip"];
    let t = pip.transform.unwrap();
    assert_eq!(
        (t.scale, t.x, t.y, t.opacity, t.crop),
        (0.4, 0.75, 0.25, 0.8, [0.0; 4])
    );
    assert!(pip.mute);
    assert_eq!(
        p.total_frames(),
        300,
        "overlays do not change the V1 length"
    );
    assert!(codes(&p).is_empty(), "{:?}", codes(&p));

    let mut host = FakeHost::new();
    let mut ev = |base: &Project, src: &str| eval_source(base, src, &mut host).unwrap().project;
    // Re-running moves it (to another track too); transform() keeps unspecified values.
    let moved = ev(
        &p,
        "pip = place(pip | transform(crop=(0.1, 0, 0.1, 0.2)), at=2s, track=\"v3\")",
    );
    assert!(overlay_items(&moved, "V2").is_empty());
    assert_eq!(
        overlay_items(&moved, "V3"),
        vec![("pip".to_string(), Time::from_secs(2))]
    );
    let t = moved.clips["pip"].transform.unwrap();
    assert_eq!((t.scale, t.crop), (0.4, [0.1, 0.0, 0.1, 0.2]));
    assert_eq!(
        cinecut_model::diff::diff(&p, &moved),
        vec!["~pip", "~timeline"]
    );
    // An unbound place() of a named clip uses that clip; an asset becomes a whole-file clip.
    let named = ev(
        &p,
        "logo = sea | trim(0, 1s)\nplace(logo, 5s, track=\"V3\")\nplace(sea, at=6s)",
    );
    assert_eq!(
        overlay_items(&named, "V3"),
        vec![("logo".to_string(), Time::from_secs(5))]
    );
    let whole = &overlay_items(&named, "V2")[1].0;
    assert_eq!(named.clips[whole].src_out, Time::from_secs(20));
    assert!(codes(&named).contains(&"VIDEO_PAST_END".to_string()));
    // transform() without arguments removes it.
    let plain = ev(&p, "pip = place(pip | transform(), at=1s)");
    assert_eq!(plain.clips["pip"].transform, None);
    // remove() takes it off its overlay track (the clip stays); the empty track disappears.
    let removed = ev(&p, "remove(pip)");
    assert!(removed.timeline.tracks.iter().all(|t| t.id != "V2"));
    assert!(removed.clips.contains_key("pip"));
    let deleted = ev(&p, "del(\"pip\")");
    assert_eq!(deleted.timeline.tracks.len(), 1);
    // Overlapping items on one track are a validation error.
    let overlap = ev(&p, "b = place(sea | trim(0, 1s), at=3s)");
    assert!(codes(&overlap).contains(&"VIDEO_OVERLAP".to_string()));
    // A transform on a V1 clip is a validation error.
    let on_v1 = ev(
        &p,
        "z = city | trim(0, 1s) | transform(scale=0.5)\nappend(z)",
    );
    assert!(codes(&on_v1).contains(&"BAD_TRANSFORM".to_string()));
}

#[test]
fn overlay_errors() {
    let base = run(PIP).unwrap().project;
    let mut host = FakeHost::new();
    let mut err = |src: &str| eval_source(&base, src, &mut host).unwrap_err();
    assert!(err("x = place(sea) | transform(scale=0.5)").contains("pipe the source instead"));
    assert!(err("x = place(sea, at=-1s)").contains("must not be negative"));
    assert!(err("x = place(sea, track=\"V1\")").contains("V1 is magnetic"));
    assert!(err("x = place(sea, track=\"A2\")").contains("\"V2\"..\"V9\""));
    assert!(err("x = place(3s)").contains("takes an asset or clip"));
    assert!(err("x = sea | transform(pos=0.5)").contains("pos must be (x, y)"));
    assert!(err("x = sea | transform(crop=(0.1, 0.1))").contains("crop must be"));
    assert!(err("x = sea | transform(size=2)").contains("has no argument 'size'"));
    assert!(err("c = sea | trim(0, 1s)\nremove(c)").contains("not on V1 or an overlay track"));
    assert!(err("place = 3").contains("built-in name"));
}

#[test]
fn speed_changes_timeline_length_exactly() {
    use cinecut_model::time::Speed;
    let out = run(r#"
project(fps=30)
city = load("city.mp4")
fast = city | trim(0, 4s) | speed(2)
slow = city | trim(4s, 5s) | speed(0.5) | fade_out(0.5s)
odd = city | trim(0, 1s) | speed(1.25)
pct = city | trim(0, 1s) | speed(50%)
timeline(fast, slow)
d = dur(fast)
"#)
    .unwrap();
    let p = out.project;
    assert_eq!(p.clips["fast"].speed, Speed::new(2, 1).unwrap());
    assert_eq!(p.clips["odd"].speed, Speed::new(5, 4).unwrap());
    assert_eq!(p.clips["pct"].speed, Speed::new(1, 2).unwrap());
    // 4 s at 2x + 1 s at 0.5x = 2 s + 2 s; trim stays in source time.
    assert_eq!(p.total_frames(), 120);
    assert_eq!(p.values["d"], Scalar::Time(Time::from_secs(2)));
    assert_eq!(p.clips["slow"].src_out, Time::from_secs(5));
    let note = run("c = load(\"city.mp4\")\nc2 = c | trim(0, 2s) | speed(2)\nc2").unwrap();
    assert!(note.notes[0].contains("(30f at 2x)"), "{:?}", note.notes);
    let mut host = FakeHost::new();
    let mut err = |src: &str| eval_source(&p, src, &mut host).unwrap_err();
    assert!(err("x = city | speed(0)").contains("positive"));
    assert!(err("x = city | speed(-2)").contains("positive"));
    assert!(err("x = city | speed(2s)").contains("takes a factor"));
    assert!(err("x = city | speed(\"fast\")").contains("takes a factor"));
    let fast20 = eval_source(&p, "append(city | trim(0, 1s) | speed(20))", &mut host)
        .unwrap()
        .project;
    assert!(codes(&fast20).contains(&"BAD_SPEED".to_string()));
}

#[test]
fn keyframes_for_volume_and_transform() {
    let out = run(r#"
project(fps=30, size=(1280,720))
city = load("city.mp4")
sea = load("sea.mp4")
base = city | trim(0, 10s) | volume(keys=[(0s, -20db), (2s, 0db)])
timeline(base)
pip = place(sea | trim(0, 3s) | transform(scale=[(0s, 0.2), (1s, 0.5)], pos=[(0s, (0.2, 0.8)), (1s, (0.7, 0.3))], opacity=0.8), at=1s)
"#)
    .unwrap();
    let p = out.project;
    let base = &p.clips["base"];
    assert_eq!(
        base.keys
            .volume
            .iter()
            .map(|k| (k.at, k.v))
            .collect::<Vec<_>>(),
        vec![(Time::ZERO, -20.0), (Time::from_secs(2), 0.0)]
    );
    assert_eq!(base.gain_db, 0.0);
    let pip = &p.clips["pip"];
    assert_eq!(pip.keys.scale.len(), 2);
    assert_eq!((pip.keys.pos[1].x, pip.keys.pos[1].y), (0.7, 0.3));
    assert_eq!(pip.transform.unwrap().opacity, 0.8);
    assert!(codes(&p).is_empty(), "{:?}", codes(&p));
    let mut host = FakeHost::new();
    let mut ev = |src: &str| eval_source(&p, src, &mut host);
    // A plain value replaces that property's keys; transform() drops all picture keys;
    // volume(db) drops volume keys.
    let q = ev("pip = place(pip | transform(scale=0.3), at=1s)")
        .unwrap()
        .project;
    assert!(q.clips["pip"].keys.scale.is_empty() && q.clips["pip"].keys.pos.len() == 2);
    assert_eq!(q.clips["pip"].transform.unwrap().scale, 0.3);
    let q = ev("pip = place(pip | transform(), at=1s)").unwrap().project;
    assert!(q.clips["pip"].keys.is_empty() && q.clips["pip"].transform.is_none());
    let q = ev("base = base | volume(-3db)").unwrap().project;
    assert!(q.clips["base"].keys.volume.is_empty() && q.clips["base"].gain_db == -3.0);
    // Shapes and order.
    assert!(
        ev("x = city | volume()")
            .unwrap_err()
            .contains("needs a gain")
    );
    assert!(
        ev("x = city | volume(-3db, keys=[(0s, 0db)])")
            .unwrap_err()
            .contains("not both")
    );
    assert!(
        ev("x = city | volume(keys=[0s, 0db])")
            .unwrap_err()
            .contains("(time, value) pairs")
    );
    assert!(
        ev("x = city | volume(keys=[(0s, 0db, 1)])")
            .unwrap_err()
            .contains("(time, value) pairs")
    );
    assert!(
        ev("x = sea | transform(pos=[(0s, 0.5)])")
            .unwrap_err()
            .contains("pos must be (x, y)")
    );
    let unordered = ev("append(city | trim(0, 1s) | volume(keys=[(1s, 0db), (0s, -6db)]))")
        .unwrap()
        .project;
    assert!(codes(&unordered).contains(&"BAD_KEYS".to_string()));
}

#[test]
fn split_replaces_a_clip_on_every_track() {
    let out = run(r#"
project(fps=30)
city = load("city.mp4")
song = load("song.m4a")
a = city | trim(0, 2s)
c = city | trim(10s, 14s) | fade_in(0.5s) | fade_out(1s)
b = city | trim(5s, 7s)
timeline(a, dissolve(0.5s), c, b)
pip = place(city | trim(2s, 4s), at=1s)
bed = music(song | trim(0, 3s), at=0.5s)
split(c, at=1.5s)
split(pip, at=0.5s)
split(bed, at=1s)
"#)
    .unwrap();
    let p = out.project;
    assert_eq!(v1(&p), vec!["a", "dissolve 0.5s", "c_a", "c_b", "b"]);
    assert!(!p.clips.contains_key("c") && !p.clips.contains_key("pip"));
    let (ca, cb) = (&p.clips["c_a"], &p.clips["c_b"]);
    assert_eq!(
        (ca.src_out, cb.src_in),
        (
            Time::parse_secs("11.5").unwrap(),
            Time::parse_secs("11.5").unwrap()
        )
    );
    assert_eq!(
        (ca.fade_out, cb.fade_in, cb.fade_out),
        (Time::ZERO, Time::ZERO, Time::from_secs(1))
    );
    // 2 + 4 + 2 s minus the 0.5 s dissolve: unchanged by the split.
    assert_eq!(p.total_frames(), 225);
    assert_eq!(
        overlay_items(&p, "V2"),
        vec![
            ("pip_a".to_string(), Time::from_secs(1)),
            ("pip_b".to_string(), Time::parse_secs("1.5").unwrap())
        ]
    );
    let a2: Vec<(String, Time)> = p
        .audio_track()
        .unwrap()
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Placed { clip, at } => Some((clip.clone(), *at)),
            _ => None,
        })
        .collect();
    assert_eq!(
        a2,
        vec![
            ("bed_a".to_string(), Time::parse_secs("0.5").unwrap()),
            ("bed_b".to_string(), Time::parse_secs("1.5").unwrap())
        ]
    );
    assert_eq!(p.clips["bed_b"].gain_db, -18.0);
    assert!(
        !codes(&p)
            .iter()
            .any(|c| c == "AUDIO_OVERLAP" || c == "VIDEO_OVERLAP"),
        "{:?}",
        codes(&p)
    );
    let mut host = FakeHost::new();
    let mut err = |src: &str| eval_source(&p, src, &mut host).unwrap_err();
    assert!(err("split(a, at=0s)").contains("must lie inside 'a': 1f..59f"));
    assert!(err("split(a, at=2s)").contains("must lie inside"));
    assert!(err("split(a | trim(0, 1s), at=0.5s)").contains("takes a named clip"));
    assert!(err("split(city, at=1s)").contains("takes a named clip"));
    assert!(err("c_a_a = 1\nsplit(c_a, at=0.5s)").contains("'c_a_a' already exists"));
}

#[test]
fn trim_roll_and_slip_relative_to_the_cut() {
    let out = run(r#"
project(fps=30)
city = load("city.mp4")
a = city | trim(2s, 4s)
b = city | trim(10s, 12s) | volume(keys=[(0s, -20db), (2s, 0db)])
c = city | trim(15s, 16s) | speed(2)
timeline(a, dissolve(0.5s), b, c)
a = a | trim_in(+0.5s) | trim_out(-12f)
c = c | trim_out(+0.5s)
roll(a, b, -5f)
slip(c, +3f)
"#)
    .unwrap();
    let p = out.project;
    let f = |s: &str| Time::parse_secs(s).unwrap();
    // a: in +0.5 s, out -0.4 s, then rolled 5 frames earlier.
    assert_eq!(
        (p.clips["a"].src_in, p.clips["a"].src_out),
        (f("2.5"), f("3.433333333"))
    );
    // b starts 5 frames earlier; its keys move with the material.
    assert_eq!(p.clips["b"].src_in, f("9.833333333"));
    assert_eq!(p.clips["b"].keys.volume[0].at, Time(117_600_000));
    // c at 2x: +0.5 s of timeline is 1 s of source; slip moves both ends 3 frames (6 of source).
    assert_eq!(
        (p.clips["c"].src_in, p.clips["c"].src_out),
        (f("15.2"), f("17.2"))
    );
    assert!(codes(&p).is_empty(), "{:?}", codes(&p));
    let mut host = FakeHost::new();
    let mut err = |src: &str| eval_source(&p, src, &mut host).unwrap_err();
    assert!(err("a = a | trim_in(5s)").contains("leaves less than a frame"));
    assert!(err("roll(b, a, 1f)").contains("'b' directly followed by 'a'"));
    assert!(err("roll(a, b, 100s)").contains("leaves less than a frame of 'b'"));
    assert!(err("slip(city, 1f)").contains("takes named clips"));
    assert!(err("a = a | trim_in()").contains("missing argument 'by'"));
    // Rolling the cut keeps the timeline length; trimming the head of a clip ripples V1.
    let before = p.total_frames();
    let rolled = eval_source(&p, "roll(b, c, +2f)", &mut host)
        .unwrap()
        .project;
    assert_eq!(rolled.total_frames(), before);
    let rippled = eval_source(&p, "b = b | trim_in(+10f)", &mut host)
        .unwrap()
        .project;
    assert_eq!(rippled.total_frames(), before - 10);
}

#[test]
fn markers_label_times_and_resolve_them() {
    let out = run(r#"
project(fps=30)
city = load("city.mp4")
song = load("song.m4a")
timeline(city | trim(0, 10s))
marker(4s, "drop")
marker(1s, "beat")
marker(3s, "beat")
marker(4s, "drop")
bed = music(song | trim(0, 2s), at=marker("drop"))
t = marker("beat", n=2)
"#)
    .unwrap();
    let p = out.project;
    assert!(out.notes.is_empty(), "{:?}", out.notes);
    let m: Vec<(Time, &str)> = p.markers.iter().map(|m| (m.at, m.label.as_str())).collect();
    assert_eq!(
        m,
        vec![
            (Time::from_secs(1), "beat"),
            (Time::from_secs(3), "beat"),
            (Time::from_secs(4), "drop")
        ],
        "sorted, duplicates kept once"
    );
    assert_eq!(p.audio_layout()[0].start, Time::from_secs(4));
    assert_eq!(p.values["t"], Scalar::Time(Time::from_secs(3)));
    let mut host = FakeHost::new();
    let mut err = |src: &str| eval_source(&p, src, &mut host).unwrap_err();
    assert!(err("x = marker(\"beat\")").contains("marks 2 times; pick one with n="));
    assert!(
        err("x = marker(\"intro\")").contains("no marker \"intro\" (markers: beat, beat, drop)")
    );
    assert!(err("x = marker(\"beat\", n=3)").contains("n must be 1..2"));
    assert!(err("marker(2s)").contains("missing argument 'label'"));
    assert!(err("remove_markers(\"intro\")").contains("no marker"));
    let q = eval_source(&p, "remove_markers(\"beat\")", &mut host)
        .unwrap()
        .project;
    assert_eq!(q.markers.len(), 1);
    let q = eval_source(&p, "remove_markers()", &mut host)
        .unwrap()
        .project;
    assert!(q.markers.is_empty());
    let late = eval_source(&p, "marker(20s, \"end\")", &mut host)
        .unwrap()
        .project;
    assert!(codes(&late).contains(&"MARKER_PAST_END".to_string()));
    let bad = eval_source(&p, "marker(1s, \" \")", &mut host)
        .unwrap()
        .project;
    assert!(codes(&bad).contains(&"BAD_MARKER".to_string()));
}

#[test]
fn sequences_nest_and_follow_their_definition() {
    let out = run(r#"
project(fps=30)
city = load("city.mp4")
a = city | trim(0, 2s)
b = city | trim(5s, 6s)
c = city | trim(8s, 9s)
s = sequence(a, dissolve(0.5s), b)
timeline(c, s, gap(1s), s)
d = dur(s)
"#)
    .unwrap();
    let p = out.project;
    // s = 2 s + 1 s - 0.5 s = 2.5 s; timeline = 1 + 2.5 + 1 + 2.5 s.
    assert_eq!(
        p.values["d"],
        Scalar::Time(Time::parse_secs("2.5").unwrap())
    );
    assert_eq!(p.total_frames(), 210);
    let l = p.layout();
    let labels: Vec<(&str, usize)> = l.iter().map(|x| (x.label(), x.index)).collect();
    assert_eq!(
        labels,
        vec![
            ("c", 0),
            ("a", 1),
            ("dissolve", 1),
            ("b", 1),
            ("gap", 2),
            ("a", 3),
            ("dissolve", 3),
            ("b", 3)
        ]
    );
    assert!(
        codes(&p).iter().all(|c| c != "BAD_TRANSITION"),
        "{:?}",
        codes(&p)
    );
    let mut host = FakeHost::new();
    let mut ev = |base: &Project, src: &str| eval_source(base, src, &mut host);
    // Redefining s changes every use; sequences nest; a dissolve may touch a sequence's clip.
    let q = ev(
        &p,
        "s = sequence(b)\nt = sequence(c, s)\ntimeline(s, dissolve(0.5s), t)",
    )
    .unwrap()
    .project;
    assert_eq!(q.total_frames(), 30 + 60 - 15);
    // split inside a sequence, remove(s), del("s").
    let q = ev(&p, "split(a, at=1s)").unwrap().project;
    assert_eq!(
        q.sequences["s"],
        vec![
            Item::Clip { clip: "a_a".into() },
            Item::Clip { clip: "a_b".into() },
            Item::Transition {
                kind: cinecut_model::project::TransitionKind::Dissolve,
                duration: Time::from_millis(500)
            },
            Item::Clip { clip: "b".into() },
        ]
    );
    assert_eq!(q.total_frames(), 210);
    let q = ev(&p, "remove(s)").unwrap().project;
    assert_eq!(v1(&q), vec!["c", "gap 1s"]);
    let q = ev(&p, "del(\"s\")").unwrap().project;
    assert!(q.sequences.is_empty() && v1(&q) == vec!["c", "gap 1s"]);
    // Errors.
    assert!(
        ev(&p, "sequence(a)")
            .unwrap_err()
            .contains("must be assigned to a name")
    );
    assert!(
        ev(&p, "s = sequence(a, s)")
            .unwrap_err()
            .contains("would contain itself")
    );
    assert!(
        ev(&p, "e = sequence()")
            .unwrap_err()
            .contains("at least one item")
    );
    assert!(
        ev(&p, "x = s | mute")
            .unwrap_err()
            .contains("got a sequence")
    );
    assert!(
        ev(&p, "a = sequence(b)")
            .unwrap_err()
            .contains("already used")
    );
}

#[test]
fn grades_and_luts_on_clips_and_the_whole_frame() {
    use cinecut_model::look::{Grade, Lut};
    let src = "a = load(\"a.mp4\")\nc = a | trim(0, 2s) | grade(exposure=0.5, saturation=120%) | lut(\"look.cube\", mix=0.8)\nd = c | grade(contrast=1.1)\ntimeline(c, d)\ngrade(temp=-0.2)\nlut(\"look.cube\")";
    let p = run(src).unwrap().project;
    let c = p.clips["c"].look.clone().unwrap();
    assert_eq!(
        c.grade,
        Grade {
            exposure: 0.5,
            saturation: 1.2,
            ..Grade::default()
        }
    );
    assert_eq!(
        c.lut,
        Some(Lut {
            path: "/media/look.cube".into(),
            fingerprint: "fp-look".into(),
            mix: 0.8
        })
    );
    // Only the values given change.
    let d = p.clips["d"].look.clone().unwrap();
    assert_eq!((d.grade.exposure, d.grade.contrast), (0.5, 1.1));
    let whole = p.settings.look.clone().unwrap();
    assert_eq!((whole.grade.temp, whole.lut.unwrap().mix), (-0.2, 1.0));
    // grade() and lut() reset; a neutral look is not stored.
    let p = run(&format!("{src}\nc = c | grade() | lut()\ngrade()\nlut()"))
        .unwrap()
        .project;
    assert!(p.clips["c"].look.is_none() && p.settings.look.is_none());
    assert!(
        run("a = load(\"a.mp4\")\nc = a | lut(\"other.cube\")")
            .unwrap_err()
            .contains("cannot read LUT")
    );
    assert!(
        run("a = load(\"a.mp4\")\nc = a | lut(mix=0.5)")
            .unwrap_err()
            .contains("give the file first")
    );
    assert!(run("a = load(\"a.mp4\")\nc = a | grade(gamma=2)").is_err());
}

#[test]
fn music_goes_on_audio_tracks_a2_to_a9() {
    let src = format!("{BED}\nrain = music(song | trim(0, 8s), at=1s, volume=-24db, track=\"A3\")");
    let p = run(&src).unwrap().project;
    let ids: Vec<&str> = p.timeline.tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["V1", "A2", "A3"]);
    // Overlapping beds on different tracks are fine; on one track they are not.
    assert!(
        !codes(&p).contains(&"AUDIO_OVERLAP".to_string()),
        "{:?}",
        codes(&p)
    );
    let same = run(&format!("{src}\nrain = music(song | trim(0, 8s), at=1s)"))
        .unwrap()
        .project;
    assert!(
        same.timeline.tracks.iter().all(|t| t.id != "A3"),
        "moved back to A2, A3 pruned"
    );
    assert!(codes(&same).contains(&"AUDIO_OVERLAP".to_string()));
    // remove_music() takes a bed off whichever track holds it, or clears them all.
    let p = run(&format!("{src}\nremove_music(rain)")).unwrap().project;
    assert!(p.timeline.tracks.iter().all(|t| t.id != "A3"));
    let p = run(&format!("{src}\nremove_music()")).unwrap().project;
    assert_eq!(p.timeline.tracks.len(), 1);
    assert!(
        run(&format!("{BED}\nx = music(song, track=\"A10\")"))
            .unwrap_err()
            .contains("A2..A9")
    );
}

#[test]
fn beats_are_times_in_the_source_or_on_the_timeline() {
    // The fake host's songs beat every 0.5 s from 0.25 s.
    let src = format!("{BED}\nb3 = beat(song, 3)\nt1 = beat(bed, 1)\nt3 = beat(bed, 3)");
    let p = run(&src).unwrap().project;
    let time = |name: &str| match &p.values[name] {
        Scalar::Time(t) => *t,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        time("b3"),
        Time::from_millis(1250),
        "source time of the 3rd beat"
    );
    // bed plays song from 5 s at 2 s: its first beat (5.25 s) is at 2.25 s on the timeline.
    assert_eq!(time("t1"), Time::from_millis(2250));
    assert_eq!(time("t3"), Time::from_millis(3250));
    let mut host = FakeHost::new();
    host.analyzed = false;
    let e = eval_source(
        &Project::new("t"),
        &format!("{BED}\nx = beat(song, 1)"),
        &mut host,
    )
    .unwrap_err();
    assert!(e.to_string().contains("analyze=true"), "{e}");
    assert!(run(&format!("{BED}\nx = beat(song, 0)")).is_err());
    assert!(
        run(&format!("{BED}\nx = beat(song, 100)"))
            .unwrap_err()
            .contains("has 40 beats")
    );
}

#[test]
fn dips_wipes_and_slides_are_transitions() {
    let src = r#"
project(fps=30, size=(1280,720))
city = load("city.mp4")
a = city | trim(0, 2s)
b = city | trim(5s, 7s)
c = city | trim(10s, 12s)
d = city | trim(14s, 16s)
e = city | trim(17s, 19s)
timeline(a, dip(0.5s), b, wipe(10f, dir="up"), c, slide(10f), d, dip(6f, color="white"), e)
"#;
    let p = run(src).unwrap().project;
    let kinds: Vec<&str> = p
        .layout()
        .iter()
        .filter_map(|x| match &x.kind {
            PlacedKind::Transition { kind, .. } => Some(kind.name()),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        vec!["dip_black", "wipe_up", "slide_left", "dip_white"]
    );
    assert_eq!(p.total_frames(), 300 - 15 - 10 - 10 - 6);
    assert!(!validate::has_errors(&validate::validate(&p)));
    let bad = |s: &str| run(&format!("{src}\n{s}")).unwrap_err();
    assert!(bad("x = wipe(10f, dir=\"diagonal\")").contains("left, right, up, down"));
    assert!(bad("x = dip(10f, color=\"red\")").contains("black, white"));
    assert!(bad("x = slide(0s)").contains("positive"));
    // A saved project keeps the kinds.
    let json = p.to_json();
    assert!(
        json.contains("\"wipe_up\"") && json.contains("\"dip_white\""),
        "{json}"
    );
    assert_eq!(
        crate::eval::transition_call(TransitionKind::DipWhite, Time::from_millis(500)),
        "dip(0.5s, color=\"white\")"
    );
}

#[test]
fn keys_take_an_ease_each_or_for_the_call() {
    let base = "project(fps=30, size=(1280,720))\ncity = load(\"city.mp4\")\n";
    let p = run(&format!(
        "{base}a = city | trim(0, 4s) | volume(keys=[(0s, -20db, \"ease\"), (1s, -6db, \"hold\"), (2s, 0db)])\nb = city | trim(0, 4s) | volume(keys=[(0s, -20db), (2s, 0db)], ease=\"ease_out\")\ntimeline(a, b)"
    ))
    .unwrap()
    .project;
    let eases = |id: &str| -> Vec<&str> {
        p.clips[id]
            .keys
            .volume
            .iter()
            .map(|k| k.curve.ease.name())
            .collect()
    };
    assert_eq!(eases("a"), vec!["ease", "hold", "linear"]);
    assert_eq!(eases("b"), vec!["ease_out", "ease_out"]);
    let e = run(&format!(
        "{base}a = city | volume(keys=[(0s, -20db, \"bouncy\"), (2s, 0db)])"
    ))
    .unwrap_err();
    assert!(e.contains("linear, ease, ease_in, ease_out or hold"), "{e}");
}

#[test]
fn anchored_items_follow_their_v1_clips() {
    let src = r#"
project(fps=30, size=(1280,720))
city = load("city.mp4")
song = load("song.m4a")
a = city | trim(0, 2s)
b = city | trim(5s, 8s)
timeline(a, b)
bed = music(song | trim(0, 5s), at=start(b) + 0.5s)
t = title("Hi", at=end(a) - 1s, dur=1s)
pip = place(city | trim(10s, 11s), at=start(b), track="V2")
"#;
    let at = |p: &Project, id: &str| -> Time {
        p.timeline
            .tracks
            .iter()
            .flat_map(|t| &t.items)
            .find_map(|i| match i {
                Item::Placed { clip, at } if clip == id => Some(*at),
                Item::Title { title, at } if title == id => Some(*at),
                _ => None,
            })
            .unwrap()
    };
    let p = run(src).unwrap().project;
    let ms = Time::from_millis;
    assert_eq!(
        (at(&p, "bed"), at(&p, "t"), at(&p, "pip")),
        (ms(2500), ms(1000), ms(2000))
    );
    // A V1 edit moves them along.
    let mut host = FakeHost::new();
    let q = eval_source(&p, "a = city | trim(0, 3s)", &mut host)
        .unwrap()
        .project;
    assert_eq!(
        (at(&q, "bed"), at(&q, "t"), at(&q, "pip")),
        (ms(3500), ms(2000), ms(3000))
    );
    // Placing with a plain time ends the anchor.
    let r = eval_source(&q, "pip = place(pip, at=1s, track=\"V2\")", &mut host)
        .unwrap()
        .project;
    assert!(!r.anchors.contains_key("pip") && r.anchors.contains_key("bed"));
    // The clip leaves V1: the items stay and lint says so.
    let gone = eval_source(&q, "remove(b)", &mut host).unwrap().project;
    assert_eq!(at(&gone, "bed"), ms(3500));
    assert!(codes(&gone).iter().filter(|c| *c == "ANCHOR_LOST").count() == 2);
    // Anchors need a clip on V1, and are not stored in names.
    assert!(
        run(&format!("{src}\nx = start(bed)"))
            .unwrap_err()
            .contains("not on V1")
    );
    assert!(
        run(&format!("{src}\nx = start(a)"))
            .unwrap_err()
            .contains("inside at=")
    );
    // Rebuilding from the whole script leaves nothing stale.
    let base = Project::new("t");
    let once = eval_source(&base, src, &mut host).unwrap().project;
    let twice = eval_source(&once.without_edit(), src, &mut host)
        .unwrap()
        .project;
    assert_eq!(once.timeline, twice.timeline);
    assert_eq!(once.anchors, twice.anchors);
}

#[test]
fn titles_and_subtitles_take_a_weight_or_a_font_file() {
    use cinecut_model::text::Weight;
    let p = run(
        "a = title(\"x\", weight=\"medium\")\nb = title(\"x\", font=\"many.ttc\", face=\"Medium\")\nsubtitles(\"subs.srt\", font=\"many.ttc\", face=2)",
    )
    .unwrap()
    .project;
    assert_eq!(p.titles["a"].style.weight(), Weight::Medium);
    let font = p.titles["b"].style.look.font.clone().unwrap();
    assert_eq!((font.face, font.name.as_str()), (2, "Many Medium"));
    let st = p.subtitles.clone().unwrap();
    assert_eq!(st.style.look.font, Some(font));
    let err = |src: &str| run(src).unwrap_err();
    for call in ["title(\"x\", ", "subtitles(\"subs.srt\", "] {
        assert!(err(&format!("{call}weight=\"thin\")")).contains("weight must be"));
        assert!(err(&format!("{call}face=\"Medium\")")).contains("give the file too"));
        assert!(
            err(&format!("{call}font=\"one.ttf\", weight=\"bold\")"))
                .contains("cannot be combined with font=")
        );
        assert!(err(&format!("{call}font=\"gone.ttf\")")).contains("cannot use font 'gone.ttf'"));
        assert!(err(&format!("{call}font=\"many.ttc\", face=1.5)")).contains("face must be"));
    }
}

#[test]
fn text_look_parameters() {
    use cinecut_model::text::Shadow;
    for call in [
        "t = title(\"x\", pos=\"bottom\", ",
        "subtitles(\"subs.srt\", ",
    ] {
        let style = |args: &str| {
            let p = run(&format!("{call}{args})")).unwrap().project;
            match p.titles.get("t") {
                Some(t) => t.style.clone(),
                None => p.subtitles.unwrap().style,
            }
        };
        let s = style(
            "outline=0.03, outline_color=\"#102030\", shadow=true, line_height=0.9, margin=0.3",
        );
        assert_eq!(s.outline(), Some((0.03, [16, 32, 48, 255])));
        assert_eq!(s.shadow(), Some(Shadow::SOFT));
        assert_eq!((s.look.line_height, s.look.margin), (Some(0.9), Some(0.3)));
        let s = style("outline=false, shadow=false");
        assert_eq!((s.outline(), s.shadow()), (None, None));
        let s = style("bg=\"black\", radius=0.2, padding=0.1, shadow=(0.1, 0.05, 50%)");
        assert_eq!((s.radius(), s.padding(), s.outline()), (0.2, 0.1, None));
        let want = Shadow {
            blur: 0.1,
            dy: 0.05,
            opacity: 0.5,
        };
        assert_eq!(s.shadow(), Some(want));
        for (args, why) in [
            ("outline=true", "outline must be false or a width"),
            ("shadow=3", "shadow must be true, false or"),
            ("radius=0.2", "radius= has no effect: it shapes the box"),
            (
                "bg=\"black\", outline_color=\"red\"",
                "there is no outline here",
            ),
            ("pos=\"center\", margin=0.2", "margin= has no effect"),
        ] {
            let call = if args.starts_with("pos") {
                call.replace("pos=\"bottom\", ", "")
            } else {
                call.to_string()
            };
            let e = run(&format!("{call}{args})")).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }
}

#[test]
fn styles_fill_in_what_is_not_given() {
    use cinecut_model::text::{Preset, Shadow, Weight};
    let p = run(
        "a = title(\"x\", style=\"clean\")\nb = title(\"x\", style=\"clean\", size=0.1, weight=\"bold\", outline=0.02, shadow=false, bg=\"black\")\nc = title(\"x\", style=\"boxed\")\nd = title(\"x\", style=\"boxed\", bg=false, radius=0.1)",
    );
    assert!(p.unwrap_err().contains("radius= has no effect"));
    let p = run(
        "a = title(\"x\", style=\"clean\")\nb = title(\"x\", style=\"clean\", size=0.1, weight=\"bold\", outline=0.02, shadow=false, bg=\"black\")\nc = title(\"x\", style=\"boxed\")\nd = title(\"x\", style=\"boxed\", bg=false)\ne = title(\"x\", style=\"classic\")\nf = title(\"x\")\nsubtitles(\"subs.srt\", style=\"clean\")",
    )
    .unwrap()
    .project;
    let s = |id: &str| p.titles[id].style.clone();
    let clean = s("a");
    assert_eq!((clean.size, clean.weight()), (0.066, Weight::Medium));
    assert_eq!(clean.shadow(), Some(Shadow::SOFT));
    assert_eq!((clean.outline(), clean.bg), (None, None));
    let b = s("b");
    assert_eq!((b.size, b.weight(), b.shadow()), (0.1, Weight::Bold, None));
    assert!(b.outline().is_some_and(|o| o.0 == 0.02) && b.bg == Some([0, 0, 0, 255]));
    let c = s("c");
    assert_eq!(
        (c.weight(), c.outline(), c.shadow()),
        (Weight::Medium, None, None)
    );
    assert!(c.bg.is_some_and(|b| b[3] < 200) && c.radius() > 0.0);
    assert_eq!((s("d").bg, s("d").outline()), (None, None));
    assert_eq!(s("e"), s("f"), "classic is the default");
    assert!(s("f").is_classic());
    let subs = p.subtitles.clone().unwrap().style;
    assert_eq!((subs.size, subs.look.preset), (0.044, Preset::Clean));
    assert_eq!(subs.shadow(), clean.shadow());
    assert!(
        run("title(\"x\", style=\"neon\")")
            .unwrap_err()
            .contains("style must be")
    );
}

/// Runs `src` (parse, evaluate, drop of the tree) on a thread with a 2 MiB stack, the size the
/// MCP server's threads may have, and gives the value of `x` or the error.
fn run_small_stack(src: String) -> Result<Option<Scalar>, String> {
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let out = run(&src)?;
            Ok(out.project.values.get("x").cloned())
        })
        .expect("thread")
        .join()
        .expect("no stack overflow")
}

#[test]
fn long_chains_need_no_deep_stack() {
    // 2n + 1 steps for n operators: 99,999 is the longest sum the step limit allows.
    for n in [1_000, 99_999] {
        let src = format!("x = 1{}\n", "+1".repeat(n));
        assert_eq!(
            run_small_stack(src),
            Ok(Some(Scalar::Number(n as f64 + 1.0))),
            "{n}"
        );
    }
    // Far above: an orderly error, no overflow, also for the drop of the tree.
    let src = format!("x = 1{}\n", "+1".repeat(120_000));
    let e = run_small_stack(src).unwrap_err();
    assert!(e.contains("evaluation exceeded 200000 steps"), "{e}");
    let tree = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(|| parser::parse(&format!("x = 1{}\n", "*2-1".repeat(60_000))).is_ok())
        .expect("thread")
        .join()
        .expect("no stack overflow");
    assert!(tree);
    // Operations: as many as a script can hold.
    let src = format!(
        "c = load(\"a.mp4\") | trim(0s, 10s){}\nx = dur(c)\n",
        "|speed(1)".repeat(28_000)
    );
    assert_eq!(
        run_small_stack(src),
        Ok(Some(Scalar::Time(Time::from_secs(10))))
    );
    // An error deep in a chain keeps its place.
    let src = format!("x = 1{}+\"a\"\n", "+1".repeat(1_000));
    let e = run_small_stack(src).unwrap_err();
    assert!(e.starts_with("line 1:2006:"), "{e}");
}

#[test]
fn hosts_without_drawings_say_so() {
    struct Bare;
    impl Host for Bare {
        fn import(&mut self, path: &str) -> Result<Asset, String> {
            Err(path.to_string())
        }
        fn shots(&mut self, _: &Asset) -> Option<Vec<(Time, Time)>> {
            None
        }
        fn transcript(&mut self, _: &Asset) -> Option<cinecut_model::transcript::Transcript> {
            None
        }
        fn read_subtitles(&mut self, path: &str) -> Result<(String, String), String> {
            Err(path.to_string())
        }
        fn read_lut(&mut self, path: &str) -> Result<(String, String), String> {
            Err(path.to_string())
        }
        fn read_font(&mut self, path: &str, _: Option<&FaceChoice>) -> Result<FontFile, String> {
            Err(path.to_string())
        }
        fn beats(&mut self, _: &Asset) -> Option<Vec<Time>> {
            None
        }
    }
    let mut h = Bare;
    assert_eq!(
        h.read_text("a.svg", TextFile::Drawing).unwrap_err(),
        "cannot read 'a.svg': drawings and packs are not available here"
    );
    assert!(h.read_image("a.png").is_err());
    assert_eq!(TextFile::Pack.extensions(), ["cine"]);
    assert_eq!(TextFile::Drawing.max_bytes(), 256 * 1024);
}

// ---- drawings and effects ----

/// The first line of an error: its place and message.
fn first_err(src: &str) -> String {
    match run(src) {
        Ok(_) => panic!("no error: {src}"),
        Err(e) => e.lines().next().unwrap_or_default().to_string(),
    }
}

fn run_on(base: &Project, src: &str) -> Result<Outcome, String> {
    eval_source(base, src, &mut FakeHost::new())
}

const CARD: &str = r#"project(fps=25, size=(1920,1080))
talk = load("talk.mp4")
card = draw("""<svg viewBox="0 0 {w} {h}"><text>{title}</text></svg>""", dur=3s, title="Day two")
opening = talk | trim(0s, 4s)
timeline(card, opening)
"#;

#[test]
fn draw_makes_a_silent_clip_over_a_new_drawing() {
    let p = run(CARD).unwrap().project;
    let card = &p.clips["card"];
    assert_eq!(card.asset, "d1");
    assert_eq!(
        (card.src_in, card.src_out),
        (Time::ZERO, Time::from_secs(3))
    );
    let a = &p.assets["d1"];
    assert!(a.is_drawn() && a.path.is_empty() && a.media.audio.is_none());
    let d = a.drawing.as_deref().unwrap();
    assert_eq!(
        d.args,
        BTreeMap::from([("title".to_string(), FxValue::Text("Day two".into()))])
    );
    let DrawingSource::Svg {
        text,
        file,
        images,
        fonts,
    } = &d.source
    else {
        panic!("{d:?}")
    };
    assert!(text.starts_with("<svg viewBox=\"0 0 {w} {h}\">"));
    assert!(file.is_none() && images.is_empty() && fonts.is_empty());
    assert!(!validate::has_errors(&validate::validate(&p)));
    assert_eq!(p.version, 2);
    // The script once more on its result changes nothing; from scratch it gives the same bytes.
    assert_eq!(run_on(&p, CARD).unwrap().project.to_json(), p.to_json());
    assert_eq!(run(CARD).unwrap().project.to_json(), p.to_json());
    // A drawing no clip uses is not kept.
    let p = run_on(&p, "card = talk | trim(0s, 1s)\ntimeline(card)\n")
        .unwrap()
        .project;
    assert!(!p.assets.contains_key("d1"));
    assert_eq!(p.version, 1);
}

#[test]
fn drawings_from_files_bring_their_images() {
    let p = run("card = draw(\"cards/title.svg\", dur=2s, title=\"Ann\")\ntimeline(card)\n")
        .unwrap()
        .project;
    let d = p.assets["d1"].drawing.as_deref().unwrap();
    let DrawingSource::Svg { file, images, .. } = &d.source else {
        panic!("{d:?}")
    };
    assert_eq!(file.as_deref(), Some("cards/title.svg"));
    assert_eq!(images["logo.png"].path, "/media/logo.png");
    assert_eq!(d.label(), "cards/title.svg");
    // Images as values.
    let p = run(
        "card = draw(\"\"\"<svg><image href=\"{logo}\"/></svg>\"\"\", dur=1s, logo=image(\"logo.png\"))\ntimeline(card)\n",
    )
    .unwrap()
    .project;
    let d = p.assets["d1"].drawing.as_deref().unwrap();
    assert!(matches!(&d.args["logo"], FxValue::Image(f) if f.path == "/media/logo.png"));
}

#[test]
fn drawing_errors_point_into_the_script() {
    for (src, want) in [
        (
            "c = draw(\"<svg/>\")",
            "line 1:5: draw() needs dur=, the length of the clip, e.g. dur=3s",
        ),
        (
            "c = draw(dur=1s)",
            "line 1:5: draw() needs the drawing: inline SVG that starts with '<', or the path of an SVG file: draw(\"card.svg\", dur=3s, title=\"Day two\")",
        ),
        (
            "c = draw(\"<svg/>\", dur=0s)",
            "line 1:20: dur= must be at least one frame",
        ),
        (
            "c = draw(\"\"\"<svg>\n  <text>{titel}</text></svg>\"\"\", dur=1s, title=\"x\")",
            "line 2:10: unknown name 'titel' (did you mean 'title'?)",
        ),
        (
            "c = draw(\"<svg a=\\\"1\\\">{t + titel}</svg>\", dur=1s, title=\"x\")",
            "line 1:29: unknown name 'titel' (did you mean 'title'?)",
        ),
        (
            "c = draw(\"cards/bad.svg\", dur=1s)",
            "line 1:10: cards/bad.svg line 2:10: unknown name 'titl'",
        ),
        (
            "c = draw(\"missing.svg\", dur=1s)",
            "line 1:10: cannot read 'missing.svg': no such file",
        ),
        (
            "c = draw(\"<svg/>\", dur=1s, title=\"x\")",
            "line 1:28: draw(): the drawing does not use 'title'",
        ),
        (
            "t = load(\"talk.mp4\")\nc = draw(\"<svg>{x}</svg>\", dur=1s, x=t)",
            "line 2:36: x takes numbers, times, texts, booleans, lists, image(\"…\") and font(\"…\"), got a asset",
        ),
        (
            "c = draw(\"<svg>{image(\\\"nope.png\\\")}</svg>\", dur=1s)",
            "line 1:25: cannot read the image 'nope.png'",
        ),
        (
            "c = draw(\"\"\"<svg>{image(\\\"x.png\\\")}</svg>\"\"\", dur=1s)",
            "line 1:25: a backslash before a quote in {…}: write a plain quote, {image(\"logo.png\")}; nothing is escaped in a \"\"\"…\"\"\" text or a drawing file",
        ),
        (
            "x = image(\"logo.png\")",
            "line 1:5: images and fonts cannot be stored in a name; give image(\"…\") or font(\"…\") to draw() or the effect directly",
        ),
        (
            "c = draw(\"\"\"<svg>\n<script/></svg>\"\"\", dur=1s)\ntimeline(c)",
            "line 1:5: the drawing d1 (inline SVG), frame 0: line 2:1: the element <script> cannot be drawn",
        ),
    ] {
        assert_eq!(first_err(src), want, "{src}");
    }
}

const VIEWFINDER: &str = r#"talk = load("talk.mp4")
effect viewfinder(label="REC") {
  picture | grade(saturation=0)
  draw("""<svg><text>{label} {timecode(t)}</text></svg>""")
}
aside = talk | trim(2s, 5s) | viewfinder(label="CAM")
timeline(aside)
"#;

#[test]
fn effects_are_defined_and_put_on_clips() {
    let p = run(VIEWFINDER).unwrap().project;
    let def = &p.effects["viewfinder"];
    assert!(
        def.source
            .starts_with("effect viewfinder(label=\"REC\") {\n")
    );
    assert!(def.source.ends_with("</svg>\"\"\")\n}"));
    assert_eq!(
        p.clips["aside"].fx,
        vec![cinecut_model::effect::EffectUse::new(
            "viewfinder",
            BTreeMap::from([("label".to_string(), FxValue::Text("CAM".into()))])
        )]
    );
    assert!(!validate::has_errors(&validate::validate(&p)));
    assert_eq!(p.version, 2);
    // A second definition replaces the first everywhere; uses that still fit stay.
    let q = run_on(
        &p,
        "effect viewfinder(label=\"REC\", k=1) {\n  picture | opacity(k)\n  draw(\"\"\"<svg>{label}</svg>\"\"\")\n}\n",
    )
    .unwrap()
    .project;
    assert!(q.effects["viewfinder"].source.contains("opacity(k)"));
    assert_eq!(q.clips["aside"].fx, p.clips["aside"].fx);
    // Uses that no longer fit stop the run, at the definition.
    assert_eq!(
        run_on(&p, "effect viewfinder(text=\"REC\") {\n  picture\n  draw(\"\"\"<svg>{text}</svg>\"\"\")\n}\n")
            .unwrap_err()
            .lines()
            .next()
            .unwrap(),
        "line 1:1: viewfinder on clip 'aside': viewfinder has no parameter 'label'; it takes text"
    );
    // Taking effects off.
    let q = run_on(&p, "aside = aside | remove_effects()\n")
        .unwrap()
        .project;
    assert!(q.clips["aside"].fx.is_empty());
    let q = run_on(&p, "aside = aside | remove_effects(\"viewfinder\")\n")
        .unwrap()
        .project;
    assert!(q.clips["aside"].fx.is_empty());
    assert_eq!(
        run_on(&p, "aside = aside | remove_effects(\"glow\")\n")
            .unwrap_err()
            .lines()
            .next()
            .unwrap(),
        "line 1:32: the clip has no effect 'glow'; it has viewfinder"
    );
}

#[test]
fn effect_errors_say_what_to_do() {
    let with = |rest: &str| format!("{VIEWFINDER}{rest}");
    let card = "effect card(text=\"x\") {\n  draw(\"\"\"<svg>{text}</svg>\"\"\")\n}\n";
    for (src, want) in [
        (
            with("x = talk | viewfinder(lable=\"a\")"),
            "line 8:23: viewfinder(): viewfinder has no parameter 'lable' (did you mean 'label'?); it takes label",
        ),
        (
            with("x = talk | viewfinder(label=3)"),
            "line 8:23: viewfinder(): label takes a text, got a number",
        ),
        (
            with("x = talk | viewfinder(\"a\", \"b\")"),
            "line 8:28: viewfinder() takes at most 1 positional argument(s): label",
        ),
        (
            with("x = talk | viewfinder(\"a\", label=\"b\")"),
            "line 8:28: viewfinder(): 'label' is given twice",
        ),
        (
            with("x = viewfinder(dur=2s)"),
            "line 8:5: effect viewfinder treats a picture: put it on a clip, clip | viewfinder(…)",
        ),
        (
            with("s = sequence(aside)\nx = s | viewfinder()"),
            "line 9:9: effects go on clips, and the sequence 's' has no picture of its own: put viewfinder on its clips, sequence(a | viewfinder(…), b | viewfinder(…))",
        ),
        (
            with("song = load(\"song.mp3\")\nx = song | viewfinder()"),
            "line 9:12: effect viewfinder treats a picture, and 'song' is sound only: put it on a clip with a picture",
        ),
        (
            with(&format!("x = talk{}", " | viewfinder()".repeat(9))),
            "line 8:132: a clip takes at most 8 effects",
        ),
        (
            format!("talk = load(\"talk.mp4\")\n{card}x = talk | card()"),
            "line 5:12: effect card draws without a picture: use it as a clip of its own, card(…, dur=3s)",
        ),
        (
            format!("{card}x = card()"),
            "line 4:5: card() needs dur=, the length of the clip, e.g. dur=3s",
        ),
        (
            "effect trim() { picture }".to_string(),
            "line 1:8: 'trim' is a function or an operation of Cine-Pipe; give the effect another name",
        ),
        (
            "effect blink() { picture }".to_string(),
            "line 1:8: 'blink' is a word, a name or a function of the language of effects; give the effect another name",
        ),
        (
            "effect w() { picture }".to_string(),
            "line 1:8: 'w' is a word, a name or a function of the language of effects; give the effect another name",
        ),
        (
            "effect import() { picture }".to_string(),
            "line 1:8: 'import' is a function or an operation of Cine-Pipe; give the effect another name",
        ),
        (
            "effect a() { picture }\neffect b() {\n  picture | a()\n}".to_string(),
            "line 3:13: 'a' is an effect: a definition cannot use effects, also not itself; combine them on the clip: clip | b() | a()",
        ),
        (
            "effect b() {\n  picture\n  b()\n}".to_string(),
            "line 3:3: 'b' is an effect: a definition cannot use effects, also not itself; combine them on the clip: clip | b() | b()",
        ),
        (
            "x = 1\n  effect b(k) {\n    picture | opacity(kk)\n  }".to_string(),
            "line 3:23: unknown name 'kk'",
        ),
        (
            "effect b() {\n  draw(\"cards/bad.svg\")\n}".to_string(),
            "line 1:1: cards/bad.svg line 2:10: unknown name 'titl'",
        ),
        (
            "effect b() {\n  draw(\"cards/none.svg\")\n}".to_string(),
            "line 1:1: effect b: cannot read 'cards/none.svg': no such file",
        ),
        (
            with(
                "effect flash() {\n  picture | grade(saturation=p * 8)\n}\nx = aside | flash()\ntimeline(x)",
            ),
            "line 11:13: flash on clip 'x', frame 45: line 9:19: grade: saturation 4.0449 is outside 0..4",
        ),
    ] {
        assert_eq!(first_err(&src), want, "{src}");
    }
}

#[test]
fn effects_as_clips_and_packs() {
    let p = run("import(\"packs/news.cine\")\nl = strap(name=\"Ann\", dur=2s)\ntimeline(l)\n")
        .unwrap()
        .project;
    let def = &p.effects["strap"];
    assert_eq!(
        def.drawings.keys().collect::<Vec<_>>(),
        vec!["cards/lower.svg"]
    );
    assert_eq!(def.images["logo.png"].path, "/media/packs/logo.png");
    assert!(p.effects.contains_key("tint"));
    let d = p.assets[&p.clips["l"].asset].drawing.as_deref().unwrap();
    assert_eq!(d.effect(), Some("strap"));
    assert_eq!(d.args["name"], FxValue::Text("Ann".into()));
    assert!(!validate::has_errors(&validate::validate(&p)));
    for (src, want) in [
        (
            "import(\"packs/bad.cine\")",
            "line 1:1: packs/bad.cine line 2:1: a pack holds effect definitions and comments, nothing else",
        ),
        (
            "import(\"packs/nested.cine\")",
            "line 1:1: packs/nested.cine line 1:1: imports do not nest: import the other pack from the script",
        ),
        (
            "import(\"packs/broken.cine\")",
            "line 1:1: packs/broken.cine line 3:1: expected a value, found '}'",
        ),
        (
            "import(\"packs/wrong.cine\")",
            "line 1:1: packs/wrong.cine line 4:21: unknown name 'nope'",
        ),
        (
            "import(\"packs/none.cine\")",
            "line 1:8: cannot read 'packs/none.cine': no such file",
        ),
        (
            "import(\"cards/title.svg\")",
            "line 1:8: 'cards/title.svg' is not a .cine file",
        ),
    ] {
        assert_eq!(first_err(src), want, "{src}");
    }
}

#[test]
fn effects_keep_their_clock_on_split_and_restart_on_trims() {
    let p = run(&format!("{VIEWFINDER}split(aside, at=1s)\n"))
        .unwrap()
        .project;
    let part = |p: &Project, id: &str| p.clips[id].fx[0].part;
    let total = Time::from_secs(3);
    assert_eq!(
        part(&p, "aside_a"),
        Some(EffectPart {
            offset: Time::ZERO,
            total
        })
    );
    assert_eq!(
        part(&p, "aside_b"),
        Some(EffectPart {
            offset: Time::from_secs(1),
            total
        })
    );
    for script in [
        "aside_b = aside_b | trim_in(0.5s)\n",
        "aside_b = aside_b | trim(0s, 1s)\n",
        "aside_b = aside_b | speed(2)\n",
        "slip(aside_b, by=0.5s)\n",
        "roll(aside_a, aside_b, by=-0.5s)\n",
    ] {
        let q = run_on(&p, script).unwrap().project;
        assert_eq!(part(&q, "aside_b"), None, "{script}");
    }
    // Other operations keep the clock.
    let q = run_on(&p, "aside_b = aside_b | fade_in(0.2s)\n")
        .unwrap()
        .project;
    assert_eq!(part(&q, "aside_b"), part(&p, "aside_b"));
}

#[test]
fn scripts_without_effects_do_not_change() {
    // Old words stay free as names, and nothing about drawings is written.
    let p = run("image = load(\"talk.mp4\")\ndraw = image | trim(0s, 2s)\ntimeline(draw)\n")
        .unwrap()
        .project;
    assert_eq!(p.version, 1);
    assert!(p.effects.is_empty());
    assert!(!p.to_json().contains("effects"));
}

#[test]
fn drawn_clips_go_wherever_clips_go() {
    let src = format!(
        "{VIEWFINDER}badge = place(draw(\"<svg/>\", dur=2s) | transform(scale=0.2) | viewfinder(), at=1s)\noutro = draw(\"<svg><text>end</text></svg>\", dur=1s)\ntimeline(aside, outro)\n"
    );
    let p = run(&src).unwrap().project;
    let badge = &p.clips["badge"];
    assert!(p.assets[&badge.asset].is_drawn());
    assert_eq!(badge.fx.len(), 1);
    assert!(badge.transform.is_some());
    assert_eq!(p.timeline.tracks.len(), 2);
    let v1 = &p.timeline.tracks[0].items;
    assert_eq!(v1.len(), 2);
    assert!(!validate::has_errors(&validate::validate(&p)));
    // The same script gives the same bytes from scratch and on its own result.
    assert_eq!(run(&src).unwrap().project.to_json(), p.to_json());
    assert_eq!(run_on(&p, &src).unwrap().project.to_json(), p.to_json());
}

#[test]
fn fonts_as_values_and_names_apart_from_clips() {
    let src = r#"talk = load("talk.mp4")
effect talk(face=font("one.ttf"), title="") {
  picture
  draw("""<svg><text font-family="{face}">{title}</text></svg>""")
}
a = talk | talk(face=font("many.ttc", face="Medium"), title="x")
b = talk | talk(face=font("many.ttc", face=2))
timeline(a, b)
"#;
    let p = run(src).unwrap().project;
    assert_eq!(p.effects["talk"].fonts.len(), 1);
    let face = |id: &str| match &p.clips[id].fx[0].args["face"] {
        FxValue::Font(f) => (f.name.clone(), f.face),
        other => panic!("{other:?}"),
    };
    assert_eq!(face("a"), ("Many Medium".to_string(), 2));
    assert_eq!(face("b"), face("a"));
    assert!(p.assets["talk"].path.ends_with("talk.mp4"));
    for (src, want) in [
        (
            "c = draw(\"<svg/>\", dur=1s, f=font(\"one.ttf\", face=1.5))",
            "line 1:46: face must be a name (\"Medium\") or the number of the face, from 0",
        ),
        (
            "c = draw(\"<svg/>\", dur=1s, f=font(\"none.ttf\"))",
            "line 1:35: cannot use font 'none.ttf' face None",
        ),
    ] {
        assert_eq!(first_err(src), want, "{src}");
    }
}

#[test]
fn names_a_script_may_assign() {
    for name in [
        "talk",
        "_x",
        "clip2",
        "image",
        "draw",
        "font",
        "import",
        "remove_effects",
        "effect",
        "ünï",
    ] {
        assert!(is_assignable(name), "{name}");
    }
    let long = "a".repeat(65);
    for name in [
        "trim",
        "load",
        "timeline",
        "true",
        "false",
        "2x",
        "a-b",
        "",
        "a b",
        long.as_str(),
    ] {
        assert!(!is_assignable(name), "{name}");
    }
    assert!(is_assignable(&"a".repeat(64)));
    // The script says the same.
    assert!(
        run("image = load(\"talk.mp4\")\neffect = image | trim(0s, 1s)\ntimeline(effect)\n")
            .is_ok()
    );
    assert_eq!(
        first_err("trim = load(\"talk.mp4\")"),
        "line 1:1: 'trim' is a built-in name and cannot be assigned"
    );
}

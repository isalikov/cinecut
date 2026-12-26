//! Drawings and effects in the project model and the render plan: stored and read back, the
//! format version, splits that keep an effect's clock, settled drawings, plans whose ranges show
//! the frames of the whole, paint keys, validation and exports of other formats.

use cinecut_model::effect::{Drawing, DrawingSource, EffectDef, EffectPart, EffectUse};
use cinecut_model::fx::{FxValue, ImageFile, LutFile};
use cinecut_model::look::{Grade, Look};
use cinecut_model::plan::{Paint, RenderPlan, clip_alone, plan};
use cinecut_model::project::{
    Asset, AudioInfo, Clip, Item, MediaInfo, PROJECT_VERSION, Transform, TransitionKind, VideoInfo,
};
use cinecut_model::text::FontFile;
use cinecut_model::time::{Rate, Speed, Time};
use cinecut_model::{Project, edl, fcpxml, otio, validate};
use std::collections::{BTreeMap, BTreeSet};

fn footage(id: &str, rate: Rate) -> Asset {
    Asset {
        id: id.into(),
        path: format!("/m/{id}.mp4"),
        fingerprint: format!("fp-{id}"),
        media: MediaInfo {
            container: "mp4".into(),
            duration: Time::from_secs(60),
            start: Time::ZERO,
            size_bytes: 1,
            bit_rate: None,
            video: Some(VideoInfo {
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                display_width: 1920,
                display_height: 1080,
                rotation: 0,
                rate,
                vfr: false,
                duration: Some(Time::from_secs(60)),
                frames: None,
                pix_fmt: None,
                color_space: None,
                color_transfer: None,
                color_primaries: None,
                color_range: None,
            }),
            audio: Some(AudioInfo {
                codec: "aac".into(),
                sample_rate: 48_000,
                channels: 2,
                layout: None,
                duration: Some(Time::from_secs(60)),
            }),
            audio_streams: 1,
        },
        drawing: None,
    }
}

fn svg(text: &str) -> Drawing {
    Drawing {
        source: DrawingSource::Svg {
            text: text.into(),
            file: Some("cards/chapter.svg".into()),
            images: BTreeMap::new(),
            fonts: BTreeMap::new(),
        },
        args: [("title".to_string(), FxValue::Text("Day two".into()))].into(),
    }
}

fn args(pairs: &[(&str, FxValue)]) -> BTreeMap<String, FxValue> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn ms(n: i64) -> Time {
    Time::from_millis(n)
}

fn grade(exposure: f64) -> Option<Box<Look>> {
    Some(Box::new(Look {
        grade: Grade {
            exposure,
            ..Grade::default()
        },
        lut: None,
    }))
}

/// A 30 fps film. V1: `c1` (footage with an effect and a look), a 10-frame dissolve, `card` (a
/// drawing at double speed, with a look), `c2` (25 fps footage at 1.5x with an effect). V2: `pip`
/// (footage with an effect), V3: `logo` (a drawing). Frames: c1 0..90, card 80..125, c2
/// 125..205; pip 30..90, logo 75..135.
fn film() -> Project {
    let mut p = Project::new("fx");
    p.settings.fps = Rate::fps(30);
    p.assets.insert("a".into(), footage("a", Rate::fps(30)));
    p.assets.insert("b".into(), footage("b", Rate::fps(25)));
    p.effects.insert(
        "vf".into(),
        EffectDef::new("effect vf(label=\"REC\") {\n  picture\n}"),
    );
    let id = p.next_drawing_id();
    let d = Asset::drawn(
        &id,
        svg("<svg viewBox=\"0 0 {w} {h}\">{title}</svg>"),
        Time::from_secs(4),
        &p.settings,
    );
    p.assets.insert(id.clone(), d);
    let vf = |label: &str| EffectUse::new("vf", args(&[("label", FxValue::Text(label.into()))]));
    let mut c1 = Clip::new("c1", "a", Time::ZERO, Time::from_secs(3));
    c1.fx = vec![vf("REC")];
    c1.look = grade(0.5);
    let mut card = Clip::new("card", &id, ms(500), ms(3500));
    card.speed = Speed::new(2, 1).expect("a speed");
    card.look = grade(-0.5);
    let mut c2 = Clip::new("c2", "b", Time::from_secs(10), Time::from_secs(14));
    c2.speed = Speed::new(3, 2).expect("a speed");
    c2.fx = vec![vf("X")];
    let mut pip = Clip::new("pip", "a", Time::from_secs(20), Time::from_secs(22));
    pip.fx = vec![vf("PIP")];
    pip.transform = Some(Transform {
        scale: 0.5,
        ..Transform::default()
    });
    pip.look = grade(0.25);
    let logo = Clip::new("logo", &id, Time::ZERO, Time::from_secs(2));
    for c in [c1, card, c2, pip, logo] {
        p.clips.insert(c.id.clone(), c);
    }
    p.main_track_mut().items = vec![
        Item::Clip { clip: "c1".into() },
        Item::Transition {
            kind: TransitionKind::Dissolve,
            duration: Rate::fps(30).frames_to_time(10),
        },
        Item::Clip {
            clip: "card".into(),
        },
        Item::Clip { clip: "c2".into() },
    ];
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "pip".into(),
        at: Time::from_secs(1),
    });
    p.overlay_track_mut("V3").items.push(Item::Placed {
        clip: "logo".into(),
        at: ms(2500),
    });
    p.settle_drawings();
    p
}

/// Per timeline frame, the clip frames V1 shows there (two inside a dissolve).
type V1Frames = BTreeMap<i64, BTreeSet<(String, i64)>>;
/// Timeline frame, clip and clip frame of each overlay frame shown.
type OverlayFrames = BTreeSet<(i64, String, i64)>;
/// A change to a project.
type Change<'a> = &'a dyn Fn(&mut Project);

/// Which clip frames each timeline frame shows, from the segments (V1) and overlays of a plan.
fn shown(plan: &RenderPlan) -> (V1Frames, OverlayFrames) {
    let mut v1 = V1Frames::new();
    for s in &plan.segments {
        if let Some(c) = &s.clip {
            for i in 0..s.frames {
                v1.entry(s.timeline_start + i)
                    .or_default()
                    .insert((c.clone(), s.clip_frame + i));
            }
        }
    }
    let mut over = BTreeSet::new();
    for o in &plan.overlays {
        for i in 0..o.frames {
            over.insert((plan.start_frame + o.offset + i, o.clip.clone(), o.head + i));
        }
    }
    (v1, over)
}

fn paints(plan: &RenderPlan) -> BTreeMap<String, String> {
    let segs = plan.segments.iter().filter_map(|s| s.paint.as_deref());
    let overs = plan.overlays.iter().filter_map(|o| o.paint.as_deref());
    segs.chain(overs)
        .map(|p| (p.clip.clone(), p.key()))
        .collect()
}

#[test]
fn a_project_with_drawings_and_effects_reads_back_as_written() {
    let mut p = film();
    let image = ImageFile {
        path: "/m/logo.png".into(),
        fingerprint: "img".into(),
        width: 64,
        height: 32,
    };
    let font = FontFile {
        path: "/m/x.ttf".into(),
        fingerprint: "font".into(),
        face: 1,
        name: "X Medium".into(),
    };
    let mut def = EffectDef::new("effect plate(name) { draw(\"plate.svg\") }");
    def.drawings
        .insert("plate.svg".into(), "<svg>{name}</svg>".into());
    def.images.insert("logo.png".into(), image.clone());
    def.fonts.insert("x.ttf".into(), font.clone());
    def.luts.insert(
        "warm.cube".into(),
        LutFile {
            path: "/m/warm.cube".into(),
            fingerprint: "lut".into(),
        },
    );
    p.effects.insert("plate".into(), def);
    let c1 = p.clips.get_mut("c1").unwrap();
    c1.fx.push(EffectUse {
        effect: "plate".into(),
        args: args(&[
            ("name", FxValue::Text("Анна".into())),
            ("k", FxValue::Number(0.5)),
            ("at", FxValue::Time(ms(350))),
            ("on", FxValue::Bool(false)),
            ("logo", FxValue::Image(image)),
            ("font", FxValue::Font(font)),
            ("xs", FxValue::List(vec![FxValue::Number(1.0)])),
        ]),
        part: Some(EffectPart {
            offset: ms(1000),
            total: ms(3000),
        }),
    });
    let id = p.next_drawing_id();
    let d = Drawing {
        source: DrawingSource::Effect {
            name: "plate".into(),
        },
        args: args(&[("name", FxValue::Text("x".into()))]),
    };
    p.assets
        .insert(id.clone(), Asset::drawn(&id, d, ms(1500), &p.settings));
    let text = p.to_json();
    let back = Project::from_json(&text).unwrap();
    assert_eq!(back, p);
    assert_eq!(back.to_json(), text);
    assert_eq!(back.content_id(), p.content_id());
    assert!(text.contains("\n  \"version\": 2,\n"));
    assert!(
        text.contains("\"drawing\": 2"),
        "the counter is stored once used"
    );
}

#[test]
fn only_projects_with_drawings_or_effects_are_version_2() {
    let mut p = film();
    p.effects.clear();
    p.clips.values_mut().for_each(|c| c.fx.clear());
    p.clips.retain(|_, c| !c.asset.starts_with('d'));
    p.main_track_mut()
        .items
        .retain(|i| !matches!(i, Item::Clip { clip } if clip == "card"));
    p.main_track_mut()
        .items
        .retain(|i| !matches!(i, Item::Transition { .. }));
    p.remove_clip_uses("logo");
    p.counters.drawing = 0;
    p.settle_drawings();
    assert_eq!(p.format_version(), 1);
    let plain = p.to_json();
    assert!(plain.contains("\n  \"version\": 1,\n") && !plain.contains("\"drawing\""));
    assert!(!plain.contains("\"fx\":") && !plain.contains("\"effects\":"));
    let id = p.content_id();

    // Each of the three makes it version 2.
    let mut q = p.clone();
    q.effects
        .insert("e".into(), EffectDef::new("effect e() { picture }"));
    assert_eq!(q.format_version(), 2);
    let mut q = p.clone();
    q.clips
        .get_mut("c1")
        .unwrap()
        .fx
        .push(EffectUse::new("e", BTreeMap::new()));
    assert_eq!(q.format_version(), 2);
    let mut q = p.clone();
    let d = Asset::drawn("d9", svg("<svg/>"), ms(500), &q.settings);
    q.assets.insert("d9".into(), d);
    assert_eq!(q.format_version(), 2);

    // The file and the content id see the version the content needs, whatever `version` says.
    assert_eq!(q.version, 1);
    assert!(q.to_json().contains("\n  \"version\": 2,\n"));
    let mut r = q.clone();
    r.version = 2;
    assert_eq!(q.content_id(), r.content_id());
    assert_ne!(q.content_id(), id);
    // Taking it out again gives the same file and id as before.
    q.assets.remove("d9");
    assert_eq!((q.to_json(), q.content_id()), (plain, id));

    // Version 2 is read; a newer one is refused as before.
    assert_eq!(PROJECT_VERSION, 2);
    let v2 = film().to_json();
    assert_eq!(Project::from_json(&v2).unwrap().version, 2);
    let v3 = v2.replace("\"version\": 2,", "\"version\": 3,");
    assert_eq!(
        Project::from_json(&v3).unwrap_err(),
        "project format version 3 is newer than this build supports (2)"
    );
}

#[test]
fn split_halves_keep_the_effect_clock_and_trims_restart_it() {
    let fps = Rate::fps(30);
    let p = film();
    let c1 = &p.clips["c1"];
    let (a, b) = c1.split(40, fps, ("a", "b")).unwrap();
    let whole = fps.frames_to_time(90);
    let part = |c: &Clip| c.fx[0].part.unwrap();
    assert_eq!(
        part(&a),
        EffectPart {
            offset: Time::ZERO,
            total: whole
        }
    );
    assert_eq!(
        part(&b),
        EffectPart {
            offset: fps.frames_to_time(40),
            total: whole
        }
    );
    // Split again: still on the clock of the first whole clip.
    let (b1, b2) = b.split(20, fps, ("b1", "b2")).unwrap();
    assert_eq!(part(&b1), part(&b));
    assert_eq!(
        part(&b2),
        EffectPart {
            offset: fps.frames_to_time(60),
            total: whole
        }
    );
    let (a1, a2) = a.split(10, fps, ("a1", "a2")).unwrap();
    assert_eq!(part(&a1), part(&a));
    assert_eq!(part(&a2).offset, fps.frames_to_time(10));
    // Args and order stay; a trim restarts the clock.
    assert_eq!(
        (a.fx[0].args.clone(), b.fx.len()),
        (c1.fx[0].args.clone(), 1)
    );
    let mut t = b2.clone();
    t.restart_effects();
    assert!(t.fx[0].part.is_none());
    // A drawn source needs nothing: its clock is its source time.
    let card = &p.clips["card"];
    let (x, y) = card.split(15, fps, ("x", "y")).unwrap();
    assert!(x.fx.is_empty() && y.fx.is_empty());
    assert_eq!(
        y.src_in,
        card.src_in
            .saturating_add(card.speed.src(fps.frames_to_time(15)))
    );
}

/// A split leaves every frame on the same clocks: the effects' (`t`, `dur`) and the drawing's.
#[test]
fn a_split_timeline_paints_the_same_frames() {
    let fps = Rate::fps(30);
    let whole = film();
    let mut cut = whole.clone();
    for (id, n) in [("c1", 40), ("card", 15)] {
        let (a, b) = cut.clips[id]
            .split(n, fps, (&format!("{id}_a"), &format!("{id}_b")))
            .unwrap();
        cut.clips.insert(a.id.clone(), a.clone());
        cut.clips.insert(b.id.clone(), b.clone());
        let items = &mut cut.main_track_mut().items;
        let i = items
            .iter()
            .position(|it| matches!(it, Item::Clip { clip } if clip == id))
            .unwrap();
        items.splice(
            i..=i,
            [Item::Clip { clip: a.id }, Item::Clip { clip: b.id }],
        );
    }
    // Per timeline frame on V1: the effect clocks and the drawing clock of what is shown.
    type Clocks = Vec<(String, Time, Time)>;
    let clocks = |p: &Project| -> BTreeMap<i64, (Clocks, Option<Time>)> {
        let mut out: BTreeMap<i64, (Clocks, Option<Time>)> = BTreeMap::new();
        for s in &plan(p, None).unwrap().segments {
            let Some(paint) = s.paint.as_deref() else {
                continue;
            };
            for i in 0..s.frames {
                let k = s.clip_frame + i;
                let fx = paint.fx.iter().map(|u| {
                    let (offset, dur) = u
                        .part
                        .map_or((Time::ZERO, fps.frames_to_time(paint.clip_frames)), |p| {
                            (p.offset, p.total)
                        });
                    (u.call(), offset.saturating_add(fps.frames_to_time(k)), dur)
                });
                let drawn = paint.drawing.as_ref().map(|_| {
                    paint
                        .src_in
                        .saturating_add(paint.speed.src(fps.frames_to_time(k)))
                });
                let e = out.entry(s.timeline_start + i).or_default();
                e.0.extend(fx);
                e.1 = e.1.or(drawn);
            }
        }
        out
    };
    let (a, b) = (clocks(&whole), clocks(&cut));
    assert_eq!(a.len(), 205, "every V1 frame is painted");
    assert_eq!(a, b);
}

#[test]
fn settled_drawings_follow_the_settings_and_unused_ones_go() {
    let mut p = film();
    let id = p.next_drawing_id();
    p.assets.insert(
        id.clone(),
        Asset::drawn(&id, svg("<svg/>"), ms(500), &p.settings),
    );
    p.assets.remove("b");
    p.assets
        .insert("unused".into(), footage("unused", Rate::fps(30)));
    p.settings.fps = Rate::fps(25);
    (p.settings.width, p.settings.height) = (1280, 720);
    p.settle_drawings();
    assert!(!p.assets.contains_key(&id), "nobody used it");
    assert!(p.assets.contains_key("unused"), "footage stays");
    let v = p.assets["d1"].media.video.clone().unwrap();
    assert_eq!(
        (v.width, v.height, v.display_width, v.rate, v.frames),
        (1280, 720, 1280, Rate::fps(25), Some(100))
    );
    let d = &p.assets["d1"];
    assert_eq!(
        (d.path.as_str(), d.media.duration, d.media.audio.is_none()),
        ("", Time::from_secs(4), true)
    );
    assert_eq!(
        cinecut_model::plan::source_picture(d),
        Default::default(),
        "no conversion"
    );
    assert_eq!(p.version, 2);
}

#[test]
fn a_script_run_starts_without_effects_and_drawings() {
    let p = film();
    let mut q = p.without_edit();
    assert!(q.effects.is_empty() && q.assets.values().all(|a| !a.is_drawn()));
    assert_eq!((q.counters.drawing, q.version), (0, 1));
    assert!(q.assets.contains_key("a"));
    assert_eq!(q.next_drawing_id(), "d1", "numbered as in the first run");
}

#[test]
fn ranges_show_the_painted_frames_of_the_whole() {
    let p = film();
    let whole = plan(&p, None).unwrap();
    assert_eq!(whole.total_frames, 205);
    let (wv, wo) = shown(&whole);
    let keys = paints(&whole);
    assert_eq!(
        keys.keys().collect::<Vec<_>>(),
        ["c1", "c2", "card", "logo", "pip"]
    );
    // Inside the dissolve, inside the sped drawing, inside sped 25 fps footage, inside c1 and pip,
    // and one frame.
    for (from, to) in [
        (85, 150),
        (100, 110),
        (130, 140),
        (40, 60),
        (77, 78),
        (0, 205),
    ] {
        let r = plan(&p, Some((from, to))).unwrap();
        let (rv, ro) = shown(&r);
        let lo = from - r.pre_roll;
        let hi = to + r.post_roll;
        let want: BTreeMap<_, _> = wv.range(lo..hi).map(|(k, v)| (*k, v.clone())).collect();
        assert!(!rv.is_empty());
        assert_eq!(rv, want, "V1 of {from}..{to}");
        let want: BTreeSet<_> = wo
            .iter()
            .filter(|x| x.0 >= from && x.0 < to)
            .cloned()
            .collect();
        assert_eq!(ro, want, "overlays of {from}..{to}");
        for (clip, key) in paints(&r) {
            assert_eq!(keys[&clip], key, "{clip} in {from}..{to}");
        }
    }
}

#[test]
fn plans_say_who_applies_the_look_and_where_paint_draws() {
    let p = film();
    let whole = plan(&p, None).unwrap();
    let seg = |c: &str| {
        whole
            .segments
            .iter()
            .find(|s| s.clip.as_deref() == Some(c))
            .unwrap()
    };
    // With effects the painter applies the look before them; without, it stays where it was.
    let c1 = seg("c1");
    let paint = c1.paint.as_deref().unwrap();
    assert!(c1.look.is_none());
    assert_eq!(paint.look.as_ref().map(|l| l.grade.exposure), Some(0.5));
    assert_eq!(paint.inputs.len(), 1);
    let input = &paint.inputs[0];
    assert_eq!(
        (input.path.as_str(), input.src_in, input.seekable),
        ("/m/a.mp4", Time::ZERO, true)
    );
    assert_eq!(paint.effects.keys().collect::<Vec<_>>(), ["vf"]);
    let card = seg("card");
    let paint = card.paint.as_deref().unwrap();
    assert_eq!(card.look.as_ref().map(|l| l.grade.exposure), Some(-0.5));
    assert!(paint.look.is_none() && paint.inputs.is_empty() && paint.fx.is_empty());
    assert_eq!(
        (paint.src_in, paint.speed, paint.src_len),
        (ms(500), Speed::new(2, 1).unwrap(), Time::from_secs(4))
    );
    assert!(paint.effects.is_empty());
    // The sound still comes from the source; a drawing has none.
    let c2 = seg("c2");
    assert!(
        matches!(&c2.source, cinecut_model::SegmentSource::Media { path, has_audio: true, .. } if path == "/m/b.mp4")
    );
    assert!(
        matches!(&card.source, cinecut_model::SegmentSource::Media { path, has_audio: false, .. } if path.is_empty())
    );
    assert!(
        !c2.paint.as_deref().unwrap().inputs[0].seekable,
        "25 fps at 1.5x"
    );
    // Overlays: the transform applies to the painted frame, of the frame's size.
    let pip = whole.overlays.iter().find(|o| o.clip == "pip").unwrap();
    assert_eq!(pip.src_size, (1920, 1080));
    assert!(pip.look.is_none() && pip.paint.as_deref().unwrap().look.is_some());
    assert!(
        whole.audio_layers.iter().any(|l| l.clip == "pip"),
        "its sound plays"
    );
    let logo = whole.overlays.iter().find(|o| o.clip == "logo").unwrap();
    assert!(logo.path.is_empty() && logo.paint.is_some());
    assert!(!whole.audio_layers.iter().any(|l| l.clip == "logo"));
    // A clip without either has no paint.
    let mut q = p.clone();
    q.clips.get_mut("c1").unwrap().fx.clear();
    let s = &plan(&q, None).unwrap().segments[0];
    assert!(s.paint.is_none() && s.look.is_some());
}

#[test]
fn paint_keys_change_exactly_when_pixels_would() {
    let base = film();
    let key = |p: &Project, clip: &str| -> String {
        let r = plan(p, None).unwrap();
        let s = r.segments.iter().filter_map(|s| s.paint.as_deref());
        let o = r.overlays.iter().filter_map(|o| o.paint.as_deref());
        s.chain(o).find(|x| x.clip == clip).map(Paint::key).unwrap()
    };
    let k0 = (key(&base, "c1"), key(&base, "card"));
    let changed = |f: Change| {
        let mut p = base.clone();
        f(&mut p);
        let k = (key(&p, "c1"), key(&p, "card"));
        (k.0 != k0.0, k.1 != k0.1)
    };
    // What decides pixels.
    let yes: [(&str, Change, (bool, bool)); 13] = [
        (
            "frame size: the units of drawings",
            &|p| (p.settings.width, p.settings.height) = (1280, 720),
            (true, true),
        ),
        (
            "definition",
            &|p| p.effects.get_mut("vf").unwrap().source.push(' '),
            (true, false),
        ),
        (
            "argument",
            &|p| {
                p.clips.get_mut("c1").unwrap().fx[0]
                    .args
                    .insert("k".into(), FxValue::Number(1.0));
            },
            (true, false),
        ),
        (
            "rate",
            &|p| p.settings.fps = Rate::new(30000, 1001).unwrap(),
            (true, true),
        ),
        (
            "head trim",
            &|p| {
                p.clips.get_mut("c1").unwrap().src_in = ms(100);
                p.clips.get_mut("card").unwrap().src_in = ms(600);
            },
            (true, true),
        ),
        (
            "speed",
            &|p| {
                p.clips.get_mut("c1").unwrap().speed = Speed::new(1, 2).unwrap();
                p.clips.get_mut("card").unwrap().speed = Speed::new(1, 1).unwrap();
            },
            (true, true),
        ),
        (
            "look with effects",
            &|p| p.clips.get_mut("c1").unwrap().look = grade(0.1),
            (true, false),
        ),
        (
            "source content",
            &|p| p.assets.get_mut("a").unwrap().fingerprint = "new".into(),
            (true, false),
        ),
        (
            "source colours",
            &|p| {
                let v = p.assets.get_mut("a").unwrap().media.video.as_mut().unwrap();
                v.color_range = Some("pc".into());
            },
            (true, false),
        ),
        (
            "drawing text",
            &|p| {
                if let Some(d) = p.assets.get_mut("d1").unwrap().drawing.as_mut()
                    && let DrawingSource::Svg { text, .. } = &mut d.source
                {
                    text.push(' ');
                }
            },
            (false, true),
        ),
        (
            "drawing argument",
            &|p| {
                let d = p.assets.get_mut("d1").unwrap().drawing.as_mut().unwrap();
                d.args
                    .insert("title".into(), FxValue::Text("Day three".into()));
            },
            (false, true),
        ),
        (
            "tail trim: dur of the effect",
            &|p| {
                let c = p.clips.get_mut("c1").unwrap();
                c.src_out = ms(2900);
                p.clips.get_mut("card").unwrap().src_out = ms(3000);
            },
            (true, false),
        ),
        (
            "clock of a part",
            &|p| {
                p.clips.get_mut("c1").unwrap().fx[0].part = Some(EffectPart {
                    offset: ms(1000),
                    total: ms(5000),
                });
            },
            (true, false),
        ),
    ];
    for (what, f, want) in yes {
        assert_eq!(changed(f), want, "{what}");
    }
    // What does not.
    let no: [(&str, Change); 7] = [
        ("place on the timeline", &|p| {
            p.main_track_mut().items.insert(
                0,
                Item::Gap {
                    duration: Time::from_secs(1),
                },
            );
        }),
        ("fades, gain and mute", &|p| {
            let c = p.clips.get_mut("c1").unwrap();
            (c.fade_in, c.gain_db, c.mute) = (ms(300), -6.0, true);
            p.clips.get_mut("card").unwrap().fade_out = ms(200);
        }),
        ("look of a drawing without effects", &|p| {
            p.clips.get_mut("card").unwrap().look = grade(1.0)
        }),
        ("an unused definition", &|p| {
            p.effects
                .insert("other".into(), EffectDef::new("effect other() { picture }"));
        }),
        ("where the source is", &|p| {
            p.assets.get_mut("a").unwrap().path = "/moved/a.mp4".into()
        }),
        ("the template file's name", &|p| {
            if let Some(d) = p.assets.get_mut("d1").unwrap().drawing.as_mut()
                && let DrawingSource::Svg { file, .. } = &mut d.source
            {
                *file = Some("renamed.svg".into());
            }
        }),
        ("the drawing's tail", &|p| {
            p.clips.get_mut("card").unwrap().src_out = ms(3000)
        }),
    ];
    for (what, f) in no {
        let mut p = base.clone();
        f(&mut p);
        assert_eq!((key(&p, "c1"), key(&p, "card")), k0, "{what}");
    }
    // A part of a split clip runs on the whole clip's clock: where the part ends does not count.
    let mut p = base.clone();
    p.clips.get_mut("c1").unwrap().fx[0].part = Some(EffectPart {
        offset: Time::ZERO,
        total: ms(3000),
    });
    let k = key(&p, "c1");
    p.clips.get_mut("c1").unwrap().src_out = ms(2000);
    assert_eq!(key(&p, "c1"), k);
    // A renamed clip with the same content paints the same.
    let mut p = base.clone();
    let mut c = p.clips.remove("c1").unwrap();
    c.id = "c9".into();
    p.clips.insert("c9".into(), c);
    p.main_track_mut().items[0] = Item::Clip { clip: "c9".into() };
    assert_eq!(key(&p, "c9"), k0.0);
}

#[test]
fn validation_knows_effects_and_drawings() {
    let codes = |p: &Project| -> Vec<String> {
        validate::validate(p)
            .into_iter()
            .map(|d| format!("{} {}", d.code, d.object))
            .collect()
    };
    let p = film();
    let errors: Vec<_> = validate::validate(&p)
        .into_iter()
        .filter(|d| d.severity == cinecut_model::Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    // A drawing on V1 is made at the timeline's size and rate, without sound: no news.
    let quiet = codes(&p);
    assert!(!quiet.iter().any(|c| c.ends_with(" card")), "{quiet:?}");
    let mut q = p.clone();
    q.settings.fps = Rate::fps(25);
    assert!(
        !codes(&q).contains(&"RATE_CONVERSION card".to_string()),
        "even before settling"
    );

    let mut q = p.clone();
    q.effects.remove("vf");
    let c = codes(&q);
    for clip in ["c1", "c2", "pip"] {
        assert!(c.contains(&format!("EFFECT_UNKNOWN {clip}")), "{c:?}");
    }
    let mut q = p.clone();
    let d = Drawing {
        source: DrawingSource::Effect {
            name: "nope".into(),
        },
        args: BTreeMap::new(),
    };
    q.assets.get_mut("d1").unwrap().drawing = Some(Box::new(d));
    assert!(codes(&q).contains(&"EFFECT_UNKNOWN d1".to_string()));

    // Limits.
    let mut q = p.clone();
    let vf = q.clips["c1"].fx[0].clone();
    q.clips.get_mut("c1").unwrap().fx = vec![vf; 9];
    assert!(codes(&q).contains(&"TOO_MANY_EFFECTS c1".to_string()));
    for i in 0..500 {
        q.effects
            .insert(format!("e{i}"), EffectDef::new("effect e() { picture }"));
    }
    assert!(codes(&q).contains(&"TOO_MANY_EFFECTS project".to_string()));
    let mut q = p.clone();
    for i in 2..=2001 {
        let id = format!("d{i}");
        let d = Asset::drawn(&id, svg("<svg/>"), ms(500), &q.settings);
        q.assets.insert(id, d);
    }
    let c = codes(&q);
    assert!(c.contains(&"TOO_MANY_DRAWINGS project".to_string()));
    assert!(
        !c.iter().any(|c| c.starts_with("TOO_MANY_ASSETS")),
        "drawings are not footage"
    );
    let mut q = p.clone();
    let c1 = q.clips.get_mut("c1").unwrap();
    c1.fx[0].args.insert("k".into(), FxValue::Number(f64::NAN));
    c1.fx.push(EffectUse {
        effect: "vf".into(),
        args: BTreeMap::new(),
        part: Some(EffectPart {
            offset: ms(3000),
            total: ms(3000),
        }),
    });
    q.effects
        .insert("big".into(), EffectDef::new("x".repeat(256 * 1024 + 1)));
    let d = q.assets.get_mut("d1").unwrap().drawing.as_mut().unwrap();
    d.args
        .insert("t".into(), FxValue::Text("x".repeat(64 * 1024 + 1)));
    let msgs: Vec<String> = validate::validate(&q)
        .into_iter()
        .filter(|d| d.code == "BAD_EFFECT")
        .map(|d| format!("{}: {}", d.object, d.message))
        .collect();
    assert_eq!(
        msgs,
        [
            "big: the definition of 262145 bytes is longer than 262144",
            "c1: vf(k: the number NaN is not finite)",
            "c1: vf runs from 3s of a clip of 3s, outside it",
            "d1: t: a text of 65537 bytes is longer than 65536",
        ]
    );

    // Existing checks: past the end of a drawing, a drawing on an audio track.
    let mut q = p.clone();
    q.clips.get_mut("logo").unwrap().src_out = Time::from_secs(5);
    assert!(codes(&q).contains(&"OUT_OF_RANGE logo".to_string()));
    let mut q = p.clone();
    q.clips.insert(
        "hum".into(),
        Clip::new("hum", "d1", Time::ZERO, Time::from_secs(1)),
    );
    q.audio_track_mut().items.push(Item::Placed {
        clip: "hum".into(),
        at: Time::ZERO,
    });
    let d = validate::validate(&q)
        .into_iter()
        .find(|d| d.code == "NO_AUDIO_STREAM")
        .unwrap();
    assert_eq!(
        d.message,
        "'d1' is a drawing and has no sound; A2 needs audio"
    );
}

#[test]
fn exports_name_drawings_and_effects_and_never_an_empty_path() {
    let p = film();
    let e = edl::to_edl(&p);
    // Dissolved into from c1, at double speed.
    assert!(
        e.contains("BL       V     D    010 00:00:00:15 00:00:03:15 01:00:02:20 01:00:04:05"),
        "{e}"
    );
    assert!(
        e.contains("M2   BL       060.0                00:00:00:15"),
        "{e}"
    );
    assert!(
        e.contains("* CINECUT DRAWING: d1 (cards/chapter.svg)"),
        "{e}"
    );
    assert!(e.contains("* CINECUT EFFECT: vf(label=\"REC\")"), "{e}");
    assert!(!e.contains("FROM CLIP NAME: \n"), "{e}");

    let x = fcpxml::to_fcpxml(&p);
    assert!(
        x.contains("<gap name=\"card\" offset=\"17/6s\" start=\"3600s\" duration=\"4/3s\"><note>card: Cinecut drawing d1 (cards/chapter.svg)</note></gap>"),
        "{x}"
    );
    // One note on c1: its effects, and the drawing on V3 that starts over it.
    assert!(
        x.contains("<note>Cinecut effects: vf(label=&quot;REC&quot;); logo on V3 at 5/2s for 2s: Cinecut drawing d1 (cards/chapter.svg), left out</note><asset-clip ref=\"r2\" lane=\"1\""),
        "{x}"
    );
    assert!(x.contains("lane=\"1\" name=\"pip\" offset=\"1s\" start=\"20s\" duration=\"2s\"><note>Cinecut effects: vf(label=&quot;PIP&quot;)</note></asset-clip>"), "{x}");
    // c2 is sped: the note comes before its time map.
    assert!(
        x.contains("<note>Cinecut effects: vf(label=&quot;X&quot;)</note><timeMap>"),
        "{x}"
    );
    assert!(
        !x.contains("src=\"file://\"") && x.matches("<asset id=").count() == 2,
        "{x}"
    );

    let o = otio::to_otio(&p);
    let text = o.to_string();
    assert!(!text.contains("\"target_url\":\"file://\""), "{text}");
    let card = &o["tracks"]["children"][0]["children"][2];
    assert_eq!(card["name"], "card");
    let r = &card["media_references"]["DEFAULT_MEDIA"];
    assert_eq!(r["OTIO_SCHEMA"], "GeneratorReference.1");
    assert_eq!(r["generator_kind"], "cinecut.drawing");
    assert_eq!(r["parameters"]["title"], "Day two");
    assert_eq!(r["metadata"]["cinecut"]["svg"], "cards/chapter.svg");
    let c1 = &o["tracks"]["children"][0]["children"][0];
    assert_eq!(c1["metadata"]["cinecut"]["fx"][0]["effect"], "vf");
}

/// With effects the crop goes first, on the clip's own picture, so an effect that changes nothing
/// leaves a cropped picture of another shape where it was.
#[test]
fn a_cropped_clip_with_an_effect_lands_where_it_would_without() {
    let mut p = film();
    let mut tv = footage("tv", Rate::fps(30));
    if let Some(v) = tv.media.video.as_mut() {
        (v.width, v.height, v.display_width, v.display_height) = (640, 480, 640, 480);
    }
    p.assets.insert("tv".into(), tv);
    let mut c = Clip::new("old", "tv", Time::ZERO, Time::from_secs(1));
    // Partly outside the frame on the right, so validation has a rectangle to report.
    c.transform = Some(Transform {
        scale: 0.6,
        x: 0.85,
        y: 0.4,
        opacity: 1.0,
        crop: [0.1, 0.05, 0.0, 0.15],
    });
    p.clips.insert("old".into(), c);
    p.overlay_track_mut("V4").items.push(Item::Placed {
        clip: "old".into(),
        at: Time::ZERO,
    });
    let frame = (1920, 1080);
    let plain = plan(&p, None).unwrap();
    let o0 = plain.overlays.iter().find(|o| o.clip == "old").unwrap();
    assert!(o0.paint.is_none());
    let want = o0.transform.rect(o0.src_size, frame).unwrap();

    let mut q = p.clone();
    q.clips.get_mut("old").unwrap().fx = vec![EffectUse::new("vf", BTreeMap::new())];
    let fx = plan(&q, None).unwrap();
    let o1 = fx.overlays.iter().find(|o| o.clip == "old").unwrap();
    let paint = o1.paint.as_deref().unwrap();
    assert_eq!(paint.crop, [0.1, 0.05, 0.0, 0.15]);
    assert_eq!((o1.transform.crop, o1.src_size), ([0.0; 4], frame));
    assert_eq!(
        q.clips["old"].transform.unwrap().crop,
        paint.crop,
        "the project keeps it"
    );
    // The canvas is placed by the transform without crop; the picture sits in it where the
    // painter fits it (`picture_rect`).
    let canvas = o1.transform.rect(o1.src_size, frame).unwrap();
    let inner = paint.picture_rect(frame).unwrap();
    assert_eq!(inner.crop, want.crop, "the same source pixels");
    let k = (
        canvas.w as f64 / frame.0 as f64,
        canvas.h as f64 / frame.1 as f64,
    );
    let got = (
        canvas.x as f64 + inner.x as f64 * k.0,
        canvas.y as f64 + inner.y as f64 * k.1,
        inner.w as f64 * k.0,
        inner.h as f64 * k.1,
    );
    let near = |a: f64, b: i64| (a - b as f64).abs() <= 2.0;
    assert!(
        near(got.0, want.x)
            && near(got.1, want.y)
            && near(got.2, want.w as i64)
            && near(got.3, want.h as i64),
        "with the effect {got:?}, without {want:?}"
    );
    // Validation sees the same rectangle either way.
    let outside = |p: &Project| {
        validate::validate(p)
            .into_iter()
            .find(|d| d.code == "OVERLAY_OUTSIDE_FRAME" && d.object == "old")
            .map(|d| d.message)
    };
    assert!(outside(&p).is_some());
    assert_eq!(outside(&p), outside(&q));
    // The crop decides what is painted; without effects it is not part of a paint.
    let mut r = q.clone();
    if let Some(t) = r.clips.get_mut("old").unwrap().transform.as_mut() {
        t.crop = [0.0; 4];
    }
    let key = |p: &Project| {
        let pl = plan(p, None).unwrap();
        let o = pl.overlays.iter().find(|o| o.clip == "old").unwrap();
        o.paint.as_deref().unwrap().key()
    };
    assert_ne!(key(&q), key(&r));
    let logo = plain.overlays.iter().find(|o| o.clip == "logo").unwrap();
    assert_eq!(
        logo.paint.as_deref().unwrap().crop,
        [0.0; 4],
        "a plain drawing"
    );
}

/// The files a render reads to draw: of shown drawings and clips with effects and of the
/// definitions they need, not of clips off the timeline or definitions nobody uses.
#[test]
fn the_files_a_render_draws_with_are_listed_once_per_object() {
    use cinecut_model::effect::{FileKind, named_files};
    let image = |name: &str| ImageFile {
        path: format!("/i/{name}.png"),
        fingerprint: format!("fp-{name}"),
        width: 10,
        height: 10,
    };
    let font = FontFile {
        path: "/f/inter.ttf".into(),
        fingerprint: "fp-font".into(),
        face: 0,
        name: "Inter".into(),
    };
    let mut p = film();
    assert!(named_files(&p).is_empty());
    if let Some(DrawingSource::Svg { images, .. }) = (p.assets.get_mut("d1"))
        .and_then(|a| a.drawing.as_deref_mut())
        .map(|d| &mut d.source)
    {
        images.insert("bg.png".into(), image("bg"));
    }
    let mut stamp = EffectDef::new("effect stamp() {\n  draw(\"s.svg\")\n}");
    stamp.luts.insert(
        "warm.cube".into(),
        LutFile {
            path: "/l/warm.cube".into(),
            fingerprint: "fp-lut".into(),
        },
    );
    stamp.fonts.insert("inter.ttf".into(), font.clone());
    p.effects.insert("stamp".into(), stamp);
    let mut unused = EffectDef::new("effect unused() {\n  picture\n}");
    unused.images.insert("u.png".into(), image("unused"));
    p.effects.insert("unused".into(), unused);
    let pip = p.clips.get_mut("pip").expect("pip");
    pip.fx.push(EffectUse::new("stamp", BTreeMap::new()));
    let c1 = p.clips.get_mut("c1").expect("c1");
    c1.fx[0].args.insert(
        "marks".into(),
        FxValue::List(vec![
            FxValue::Image(image("mark")),
            FxValue::Font(font.clone()),
        ]),
    );
    // Off the timeline: its arguments are not read.
    let mut spare = Clip::new("spare", "a", Time::ZERO, Time::from_secs(1));
    spare.fx = vec![EffectUse::new(
        "vf",
        args(&[("logo", FxValue::Image(image("spare")))]),
    )];
    p.clips.insert("spare".into(), spare);

    let got: Vec<(String, FileKind, String, Option<String>)> = named_files(&p)
        .into_iter()
        .map(|f| (f.object, f.kind, f.path, f.name))
        .collect();
    let want = |o: &str, k, path: &str, name: Option<&str>| {
        (o.to_string(), k, path.to_string(), name.map(str::to_string))
    };
    assert_eq!(
        got,
        vec![
            want("c1", FileKind::Image, "/i/mark.png", None),
            want("c1", FileKind::Font, "/f/inter.ttf", Some("Inter")),
            want("d1", FileKind::Image, "/i/bg.png", None),
            want("stamp", FileKind::Font, "/f/inter.ttf", Some("Inter")),
            want("stamp", FileKind::Lut, "/l/warm.cube", None),
        ]
    );
    // A clip whose drawing is shown on V2 only still counts; an empty timeline names nothing.
    p.main_track_mut().items.clear();
    let objects: BTreeSet<String> = named_files(&p).into_iter().map(|f| f.object).collect();
    assert_eq!(objects, ["d1", "stamp"].map(String::from).into());
    p.timeline.tracks.truncate(1);
    assert!(named_files(&p).is_empty());
}

/// What a painter must load for one paint: its own files only, each once.
#[test]
fn a_paint_names_the_files_it_draws_with() {
    let image = |name: &str| ImageFile {
        path: format!("/i/{name}.png"),
        fingerprint: format!("fp-{name}"),
        width: 10,
        height: 10,
    };
    let font = FontFile {
        path: "/f/inter.ttf".into(),
        fingerprint: "fp-font".into(),
        face: 0,
        name: "Inter".into(),
    };
    let lut = |name: &str| LutFile {
        path: format!("/l/{name}.cube"),
        fingerprint: format!("fp-{name}"),
    };
    let mut p = film();
    let d = p
        .assets
        .get_mut("d1")
        .and_then(|a| a.drawing.as_deref_mut());
    if let Some(DrawingSource::Svg { images, fonts, .. }) = d.map(|d| &mut d.source) {
        images.insert("bg.png".into(), image("bg"));
        fonts.insert("inter.ttf".into(), font.clone());
    }
    let vf = p.effects.get_mut("vf").expect("vf");
    vf.luts.insert("warm.cube".into(), lut("warm"));
    vf.images.insert("bg.png".into(), image("bg"));
    let c1 = p.clips.get_mut("c1").expect("c1");
    c1.fx[0].args.insert(
        "marks".into(),
        FxValue::List(vec![
            FxValue::Image(image("mark")),
            FxValue::Font(font.clone()),
        ]),
    );
    // A drawn source with effects: its look's LUT is the painter's.
    let card = p.clips.get_mut("card").expect("card");
    card.fx = vec![EffectUse::new("vf", BTreeMap::new())];
    card.look = Some(Box::new(Look {
        grade: Grade::default(),
        lut: Some(cinecut_model::look::Lut {
            path: "/l/film.cube".into(),
            fingerprint: "fp-film".into(),
            mix: 1.0,
        }),
    }));
    // Footage with effects: its look's LUT is the decoder's.
    p.clips.get_mut("c1").expect("c1").look = card_look(&p);
    let paints = |p: &Project| -> BTreeMap<String, Paint> {
        let r = plan(p, None).expect("a plan");
        let s = r.segments.iter().filter_map(|s| s.paint.as_deref());
        let o = r.overlays.iter().filter_map(|o| o.paint.as_deref());
        let listed: Vec<&Paint> = r.paints().collect();
        assert_eq!(listed, s.clone().chain(o.clone()).collect::<Vec<_>>());
        s.chain(o).map(|x| (x.clip.clone(), x.clone())).collect()
    };
    let all = paints(&p);
    let paths = |clip: &str| {
        let f = all[clip].files();
        let mut v: Vec<String> = f.images.iter().map(|i| i.path.clone()).collect();
        v.extend(f.fonts.iter().map(|i| i.path.clone()));
        v.extend(f.luts.iter().map(|i| i.path.clone()));
        v
    };
    assert_eq!(
        paths("c1"),
        ["/i/mark.png", "/i/bg.png", "/f/inter.ttf", "/l/warm.cube"],
        "arguments, then the definition; the look's LUT is the decoder's"
    );
    assert_eq!(
        paths("card"),
        ["/i/bg.png", "/f/inter.ttf", "/l/film.cube", "/l/warm.cube"],
        "template, look, definition; bg.png once"
    );
    assert_eq!(
        paths("logo"),
        ["/i/bg.png", "/f/inter.ttf"],
        "no effects: no look"
    );
    assert_eq!(all["logo"].frame, (1920, 1080));
}

fn card_look(p: &Project) -> Option<Box<Look>> {
    p.clips["card"].look.clone()
}

#[test]
fn a_definition_alone_is_painted_with_its_defaults() {
    let p = film();
    let fps = p.settings.fps;
    let over = cinecut_model::plan::effect_paint(&p, "vf", 90, true).expect("a paint");
    assert_eq!(over.clip, "effect:vf");
    assert_eq!((over.drawing.as_ref(), over.fx.len()), (None, 1));
    assert!(over.fx[0].args.is_empty(), "its defaults");
    assert_eq!(
        over.inputs.len(),
        1,
        "a neutral picture stands for the clip's"
    );
    assert_eq!(over.inputs[0].size, (p.settings.width, p.settings.height));
    assert_eq!(
        (over.clip_frames, over.src_len),
        (90, fps.frames_to_time(90))
    );
    assert_eq!(over.effects.keys().collect::<Vec<_>>(), ["vf"]);
    let alone = cinecut_model::plan::effect_paint(&p, "vf", 90, false).expect("a paint");
    assert!(alone.inputs.is_empty() && alone.fx.is_empty());
    assert_eq!(
        alone.drawing.as_ref().and_then(Drawing::effect),
        Some("vf"),
        "drawn as a clip of its own"
    );
    assert_ne!(over.key(), alone.key());
    assert!(cinecut_model::plan::effect_paint(&p, "none", 90, true).is_none());
}

#[test]
fn a_clip_alone_is_planned_as_on_its_track_without_the_rest() {
    let mut p = film();
    let pip = p.clips.get_mut("pip").expect("pip");
    pip.transform = Some(Transform {
        scale: 0.5,
        x: 0.2,
        opacity: 0.7,
        crop: [0.1, 0.0, 0.2, 0.05],
        ..Transform::default()
    });
    pip.fade_in = ms(300);
    pip.fade_out = ms(300);
    let whole = paints(&plan(&p, None).expect("a plan"));
    // Another clip that cannot be planned does not keep these from it.
    p.clips
        .insert("lost".into(), Clip::new("lost", "nowhere", ms(0), ms(500)));
    p.main_track_mut().items.push(Item::Clip {
        clip: "lost".into(),
    });
    assert!(plan(&p, None).is_err());

    let frames = p.clips["pip"].frames(p.settings.fps);
    let alone = clip_alone(&p, "pip", true, (10, frames)).expect("a plan of the clip alone");
    assert!(alone.segments.iter().all(|s| s.paint.is_none()));
    let [o] = alone.overlays.as_slice() else {
        panic!("one overlay: {:?}", alone.overlays);
    };
    assert_eq!(
        (o.clip.as_str(), o.head, o.frames),
        ("pip", 10, frames - 10)
    );
    assert_eq!((o.fade_in_frames, o.fade_out_frames), (0, 0));
    // The crop comes before the effects, in the paint; nothing of the timeline's placing.
    assert_eq!(o.transform, Transform::default());
    let paint = o.paint.as_deref().expect("painted");
    assert_eq!(paint.crop, [0.1, 0.0, 0.2, 0.05]);
    // The same picture as on the timeline.
    assert_eq!(paints(&alone)["pip"], whole["pip"]);

    let alone = clip_alone(&p, "c2", false, (5, 20)).expect("a plan of the clip alone");
    let [s] = alone.segments.as_slice() else {
        panic!("one segment: {:?}", alone.segments);
    };
    assert_eq!(
        (s.clip.as_deref(), s.clip_frame, s.frames),
        (Some("c2"), 5, 15)
    );
    assert!(alone.overlays.is_empty());
    assert_eq!(paints(&alone)["c2"], whole["c2"]);

    let missing = clip_alone(&p, "nope", false, (0, 1)).expect_err("no such clip");
    assert_eq!(missing[0].code, "UNKNOWN_CLIP");
}

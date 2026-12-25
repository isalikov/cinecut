//! OpenTimelineIO export: a project as an `.otio` JSON document (OTIO's file format,
//! `Timeline.1`). Pure: no I/O.
//!
//! Mapping:
//! - V1 (sequences expanded) becomes a video track of `Clip.2`/`Gap.1`; every time is a
//!   `RationalTime.1` at the project frame rate.
//! - A dissolve of d frames, which in Cinecut overlaps its two clips, becomes an OTIO
//!   `Transition.1` (`SMPTE_Dissolve`) centred on a cut placed `floor(d/2)` frames into the
//!   overlap, with `in_offset = floor(d/2)` and `out_offset = d - floor(d/2)`: the frames
//!   blended are exactly Cinecut's.
//! - Overlay tracks V2..V9 and A2 become tracks with gaps between their positioned items.
//! - Timeline markers become `Marker.2` on the top-level stack.
//! - Speed becomes a `LinearTimeWarp.1` effect with the clip's timeline duration as its source
//!   range duration. Fades, gain, mute, transform, keyframes and the grade/LUT go to the
//!   clip's `metadata.cinecut`; titles, subtitles and the whole frame's grade/LUT to the
//!   timeline's `metadata.cinecut` (OTIO has no representation for them).
//! - A drawn clip has no file: its media reference is a `GeneratorReference.1` of kind
//!   `cinecut.drawing`, with the drawing's arguments as `parameters` and what it draws (template
//!   file or effect) in its `metadata.cinecut`. Effects on a clip go to the clip's
//!   `metadata.cinecut.fx` as Cinecut stores them.

use crate::fx::FxValue;
use crate::project::{Asset, Clip, Item, PlacedKind, Project, TransitionKind};
use crate::time::{FLICKS, Rate, Time};
use serde_json::{Value, json};

fn rate_f(fps: Rate) -> f64 {
    fps.num as f64 / fps.den as f64
}

/// A time in frames at the project rate (fractional when it falls between frames).
fn rt(t: Time, fps: Rate) -> Value {
    let v = t.0 as f64 * fps.num as f64 / (FLICKS as f64 * fps.den as f64);
    json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": rate_f(fps), "value": v })
}

fn rt_frames(n: i64, fps: Rate) -> Value {
    json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": rate_f(fps), "value": n as f64 })
}

fn range(start: Value, duration: Value) -> Value {
    json!({ "OTIO_SCHEMA": "TimeRange.1", "start_time": start, "duration": duration })
}

fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// What OTIO cannot express about a clip, for `metadata.cinecut`.
fn clip_meta(c: &Clip) -> Value {
    let mut m = json!({ "clip": c.id });
    if c.fade_in.0 > 0 {
        m["fade_in_s"] = json!(c.fade_in.as_secs_f64());
    }
    if c.fade_out.0 > 0 {
        m["fade_out_s"] = json!(c.fade_out.as_secs_f64());
    }
    if c.gain_db != 0.0 {
        m["gain_db"] = json!(c.gain_db);
    }
    if c.mute {
        m["mute"] = json!(true);
    }
    if let Some(t) = &c.transform {
        m["transform"] = json!(t);
    }
    if !c.keys.is_empty() {
        m["keys"] = json!(c.keys);
    }
    if let Some(l) = &c.look {
        m["look"] = json!(l);
    }
    if let Some(d) = &c.duck {
        m["duck"] = json!(d);
    }
    if !c.fx.is_empty() {
        m["fx"] = json!(c.fx);
    }
    m
}

/// A value as a plain OTIO parameter: times in seconds, files by path.
fn plain(v: &FxValue) -> Value {
    match v {
        FxValue::Time(t) => json!(t.as_secs_f64()),
        FxValue::Number(x) => json!(x),
        FxValue::Text(s) => json!(s),
        FxValue::Bool(b) => json!(b),
        FxValue::List(items) => items.iter().map(plain).collect(),
        FxValue::Image(f) => json!(f.path),
        FxValue::Font(f) => json!(f.path),
    }
}

/// The media reference of an asset: its file, or the generator of a drawing.
fn media_reference(a: &Asset, fps: Rate) -> Value {
    let available = range(rt(Time::ZERO, fps), rt(a.media.duration, fps));
    let Some(d) = &a.drawing else {
        return json!({
            "OTIO_SCHEMA": "ExternalReference.1",
            "name": a.file_name(),
            "target_url": file_url(&a.path),
            "available_range": available,
            "metadata": {}
        });
    };
    let params: serde_json::Map<String, Value> = (d.args.iter())
        .map(|(k, v)| (k.clone(), plain(v)))
        .collect();
    let mut what = json!({ "asset": a.id });
    match &d.source {
        crate::effect::DrawingSource::Svg { file, .. } => {
            what["svg"] = json!(file.as_deref().unwrap_or("inline"));
        }
        crate::effect::DrawingSource::Effect { name } => what["effect"] = json!(name),
    }
    json!({
        "OTIO_SCHEMA": "GeneratorReference.1",
        "name": a.id,
        "generator_kind": "cinecut.drawing",
        "parameters": params,
        "available_range": available,
        "metadata": { "cinecut": what }
    })
}

fn clip_item(p: &Project, c: &Clip, src_start: Time, frames: Value, fps: Rate) -> Value {
    let a = &p.assets[&c.asset];
    let mut effects = Vec::new();
    if !c.speed.is_one() {
        effects.push(json!({
            "OTIO_SCHEMA": "LinearTimeWarp.1",
            "name": "speed",
            "effect_name": "LinearTimeWarp",
            "time_scalar": c.speed.as_f64(),
            "metadata": {}
        }));
    }
    let meta = clip_meta(c);
    json!({
        "OTIO_SCHEMA": "Clip.2",
        "name": c.id,
        "source_range": range(rt(src_start, fps), frames),
        "media_references": { "DEFAULT_MEDIA": media_reference(a, fps) },
        "active_media_reference_key": "DEFAULT_MEDIA",
        "effects": effects,
        "markers": [],
        "enabled": true,
        "metadata": { "cinecut": meta }
    })
}

fn gap(frames: Value) -> Value {
    json!({
        "OTIO_SCHEMA": "Gap.1",
        "name": "",
        "source_range": range(json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": frames["rate"], "value": 0.0 }), frames),
        "effects": [],
        "markers": [],
        "enabled": true,
        "metadata": {}
    })
}

fn track(name: &str, kind: &str, children: Vec<Value>) -> Value {
    json!({
        "OTIO_SCHEMA": "Track.1",
        "name": name,
        "kind": kind,
        "children": children,
        "effects": [],
        "markers": [],
        "enabled": true,
        "source_range": null,
        "metadata": {}
    })
}

/// V1 as OTIO items: clips trimmed to the cuts placed inside dissolves, gaps and transitions.
fn v1_items(p: &Project) -> Vec<Value> {
    let fps = p.settings.fps;
    let layout = p.layout();
    // Where each placed clip's OTIO item starts and ends (a dissolve moves both).
    let mut lo: Vec<i64> = layout.iter().map(|x| x.start).collect();
    let mut hi: Vec<i64> = layout.iter().map(|x| x.end()).collect();
    for (i, x) in layout.iter().enumerate() {
        if let PlacedKind::Transition { .. } = x.kind {
            let cut = x.start + x.frames / 2;
            if i > 0 {
                hi[i - 1] = cut;
            }
            if i + 1 < layout.len() {
                lo[i + 1] = cut;
            }
        }
    }
    let mut out = Vec::new();
    for (i, x) in layout.iter().enumerate() {
        match &x.kind {
            PlacedKind::Clip {
                clip,
                src_in,
                speed,
                ..
            } => {
                let c = &p.clips[clip];
                let head = fps.frames_to_time(lo[i] - x.start);
                out.push(clip_item(
                    p,
                    c,
                    src_in.saturating_add(speed.src(head)),
                    rt_frames(hi[i] - lo[i], fps),
                    fps,
                ));
            }
            PlacedKind::Gap => out.push(gap(rt_frames(x.frames, fps))),
            PlacedKind::Transition { kind, .. } => {
                let h = x.frames / 2;
                out.push(json!({
                    "OTIO_SCHEMA": "Transition.1",
                    "name": kind.name(),
                    "transition_type": if *kind == TransitionKind::Dissolve {
                        "SMPTE_Dissolve"
                    } else {
                        "Custom_Transition"
                    },
                    "in_offset": rt_frames(h, fps),
                    "out_offset": rt_frames(x.frames - h, fps),
                    "parameters": {},
                    "enabled": true,
                    "metadata": { "cinecut": { "kind": kind.name() } }
                }));
            }
        }
    }
    out
}

/// The project as an OTIO `Timeline.1` document.
pub fn to_otio(p: &Project) -> Value {
    let fps = p.settings.fps;
    let mut tracks = vec![track("V1", "Video", v1_items(p))];
    // Overlay video tracks, in drawing order, with gaps between their items.
    let overlays = p.overlay_layout();
    let mut names: Vec<String> = overlays.iter().map(|o| o.track.clone()).collect();
    names.dedup();
    for name in names {
        let mut children = Vec::new();
        let mut cursor = 0;
        for o in overlays.iter().filter(|o| o.track == name) {
            if o.start > cursor {
                children.push(gap(rt_frames(o.start - cursor, fps)));
            }
            children.push(clip_item(
                p,
                &p.clips[&o.clip],
                o.src_in,
                rt_frames(o.frames, fps),
                fps,
            ));
            cursor = o.end();
        }
        tracks.push(track(&name, "Video", children));
    }
    // A2..A9: positioned audio, exact times, one OTIO track each.
    let audio = p.audio_layout();
    let mut ids: Vec<&str> = audio.iter().map(|x| x.track.as_str()).collect();
    ids.dedup();
    for id in ids {
        let mut children = Vec::new();
        let mut cursor = Time::ZERO;
        for x in audio.iter().filter(|x| x.track == id) {
            if x.start > cursor {
                children.push(gap(rt(x.start.saturating_sub(cursor), fps)));
            }
            children.push(clip_item(
                p,
                &p.clips[&x.clip],
                x.src_in,
                rt(x.end.saturating_sub(x.start), fps),
                fps,
            ));
            cursor = x.end;
        }
        tracks.push(track(id, "Audio", children));
    }
    let markers: Vec<Value> = p
        .markers
        .iter()
        .map(|m| {
            json!({
                "OTIO_SCHEMA": "Marker.2",
                "name": m.label,
                "marked_range": range(rt(m.at, fps), rt_frames(0, fps)),
                "color": "RED",
                "comment": "",
                "metadata": {}
            })
        })
        .collect();
    let mut meta = json!({ "version": 1, "fps": format!("{}/{}", fps.num, fps.den),
        "size": [p.settings.width, p.settings.height] });
    if !p.titles.is_empty() {
        meta["titles"] = json!(p
            .title_layout()
            .iter()
            .map(|t| {
                let tt = &p.titles[&t.title];
                json!({ "id": tt.id, "text": tt.text, "start_frame": t.start, "frames": t.frames })
            })
            .collect::<Vec<_>>());
    }
    if let Some(st) = &p.subtitles {
        meta["subtitle_cues"] = json!(st.cues.len());
    }
    if let Some(l) = &p.settings.look {
        meta["look"] = json!(l);
    }
    if p.main_track()
        .items
        .iter()
        .any(|i| matches!(i, Item::Sequence { .. }))
    {
        meta["sequences_expanded"] = json!(true);
    }
    json!({
        "OTIO_SCHEMA": "Timeline.1",
        "name": p.name,
        "global_start_time": null,
        "metadata": { "cinecut": meta },
        "tracks": {
            "OTIO_SCHEMA": "Stack.1",
            "name": "tracks",
            "children": tracks,
            "effects": [],
            "markers": markers,
            "enabled": true,
            "source_range": null,
            "metadata": {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Asset, Marker, MediaInfo, TransitionKind, VideoInfo};
    use crate::time::Speed;

    fn project() -> Project {
        let mut p = Project::new("Cut");
        p.settings.fps = Rate::fps(30);
        p.assets.insert(
            "a".into(),
            Asset {
                id: "a".into(),
                path: "/m/my clip.mp4".into(),
                fingerprint: "f".into(),
                drawing: None,
                media: MediaInfo {
                    container: "mp4".into(),
                    duration: Time::from_secs(60),
                    start: Time::ZERO,
                    size_bytes: 1,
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
                        duration: Some(Time::from_secs(60)),
                        frames: None,
                        pix_fmt: None,
                        color_space: None,
                        color_transfer: None,
                        color_primaries: None,
                        color_range: None,
                    }),
                    audio: None,
                    audio_streams: 0,
                },
            },
        );
        let mut c1 = Clip::new("c1", "a", Time::from_secs(1), Time::from_secs(3));
        c1.fade_in = Time::from_millis(500);
        let mut c2 = Clip::new("c2", "a", Time::from_secs(10), Time::from_secs(12));
        c2.speed = Speed::new(2, 1).unwrap();
        p.clips.insert("c1".into(), c1);
        p.clips.insert("c2".into(), c2);
        p.clips.insert(
            "c3".into(),
            Clip::new("c3", "a", Time::from_secs(20), Time::from_secs(22)),
        );
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip { clip: "c3".into() },
            Item::Transition {
                kind: TransitionKind::Dissolve,
                duration: Time::from_millis(500),
            },
            Item::Clip { clip: "c2".into() },
        ];
        p.markers.push(Marker {
            at: Time::from_secs(2),
            label: "drop".into(),
        });
        p
    }

    #[test]
    fn v1_maps_clips_gaps_and_centred_dissolves() {
        let p = project();
        let v = to_otio(&p);
        assert_eq!(v["OTIO_SCHEMA"], "Timeline.1");
        let v1 = &v["tracks"]["children"][0];
        assert_eq!(
            (v1["name"].as_str(), v1["kind"].as_str()),
            (Some("V1"), Some("Video"))
        );
        let kids = v1["children"].as_array().unwrap();
        let schema: Vec<&str> = kids
            .iter()
            .map(|k| k["OTIO_SCHEMA"].as_str().unwrap())
            .collect();
        assert_eq!(
            schema,
            vec!["Clip.2", "Gap.1", "Clip.2", "Transition.1", "Clip.2"]
        );
        let val = |x: &Value| x["value"].as_f64().unwrap();
        // c1: 60 frames from source frame 30, with its fade in the metadata.
        assert_eq!(val(&kids[0]["source_range"]["start_time"]), 30.0);
        assert_eq!(val(&kids[0]["source_range"]["duration"]), 60.0);
        assert_eq!(kids[0]["metadata"]["cinecut"]["fade_in_s"], 0.5);
        assert_eq!(
            kids[0]["media_references"]["DEFAULT_MEDIA"]["target_url"],
            "file:///m/my%20clip.mp4"
        );
        // c3 (60f) dissolves into c2 (2 s at 2x = 30f) over 15 frames: the cut sits 7 frames
        // into the overlap, so c3 keeps 52 frames and c2 starts 7 frames (14 of source) in.
        assert_eq!(val(&kids[2]["source_range"]["duration"]), 52.0);
        assert_eq!(
            (val(&kids[3]["in_offset"]), val(&kids[3]["out_offset"])),
            (7.0, 8.0)
        );
        assert_eq!(val(&kids[4]["source_range"]["start_time"]), 300.0 + 14.0);
        assert_eq!(val(&kids[4]["source_range"]["duration"]), 23.0);
        assert_eq!(kids[4]["effects"][0]["time_scalar"], 2.0);
        // Item durations add up to the timeline: 60 + 30 + 52 + 23 = 165 = 60+30+60+30-15.
        let total: f64 = kids
            .iter()
            .filter(|k| k["OTIO_SCHEMA"] != "Transition.1")
            .map(|k| val(&k["source_range"]["duration"]))
            .sum();
        assert_eq!(total, p.total_frames() as f64);
        let m = &v["tracks"]["markers"][0];
        assert_eq!(
            (m["name"].as_str(), val(&m["marked_range"]["start_time"])),
            (Some("drop"), 60.0)
        );
        // It is valid JSON text.
        let text = serde_json::to_string_pretty(&v).unwrap();
        assert!(serde_json::from_str::<Value>(&text).is_ok());
    }
}

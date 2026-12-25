//! CMX3600 EDL export. Pure: no I/O.
//!
//! V1 (sequences expanded) becomes cut events (`C`); a dissolve becomes a two-line event: the
//! outgoing clip at the point where the dissolve starts (zero length) and the incoming clip
//! with `D <frames>`, which in CMX3600 makes the outgoing clip continue for that many frames —
//! exactly the frames Cinecut blends in its overlap. Gaps are left out (the record times jump).
//! A2 items follow as `A2` events. Sped clips get an `M2` motion line (source frames per
//! second). Timecodes are non-drop-frame at the project's rounded integer rate, the record
//! side starting at 01:00:00:00. Reels are `AX` with the file name in a `FROM CLIP NAME`
//! comment. A drawn clip has no file: its event uses the black reel `BL`, with a `CINECUT
//! DRAWING` comment naming it. Effects on a clip are listed in `CINECUT EFFECT` comments.
//! Overlay tracks, titles, fades, gain and keyframes are not representable and are left out.

use crate::project::{Asset, PlacedKind, Project, TransitionKind};
use crate::time::{Rate, Time};

/// The reel of an event: black for a drawing, otherwise any source.
fn reel(a: &Asset) -> &'static str {
    if a.is_drawn() { "BL" } else { "AX" }
}

/// The comment that names the source: its file, or the drawing.
fn source_name(a: &Asset) -> String {
    match &a.drawing {
        Some(d) => format!("* CINECUT DRAWING: {} ({})", a.id, d.label()),
        None => format!("* FROM CLIP NAME: {}", a.file_name()),
    }
}

/// `HH:MM:SS:FF` of a frame count at an integer timecode rate.
fn tc(frames: i64, base: i64) -> String {
    let f = frames.max(0);
    let (h, m, s, fr) = (
        f / (3600 * base),
        f / (60 * base) % 60,
        f / base % 60,
        f % base,
    );
    format!("{h:02}:{m:02}:{s:02}:{fr:02}")
}

/// Frames of a source time at the project rate (nearest).
fn frames(t: Time, fps: Rate) -> i64 {
    fps.time_to_frames_round(t)
}

/// The project as a CMX3600 EDL.
pub fn to_edl(p: &Project) -> String {
    let fps = p.settings.fps;
    // Timecode counts whole frames at the rate rounded to an integer (29.97 counts as 30,
    // non-drop-frame).
    let base = ((fps.num as f64 / fps.den as f64).round() as i64).max(1);
    let rec0 = 3600 * base;
    let mut out = format!(
        "TITLE: {}\nFCM: NON-DROP FRAME\n\n",
        p.name.replace(['\n', '\r'], " ")
    );
    let mut n = 0;
    let mut event = |out: &mut String, lines: &[String], comment: &[String]| {
        n += 1;
        for l in lines {
            out.push_str(&format!("{n:03}  {l}\n"));
        }
        for c in comment {
            out.push_str(&format!("{c}\n"));
        }
        out.push('\n');
    };
    let layout = p.layout();
    for (i, x) in layout.iter().enumerate() {
        let PlacedKind::Clip {
            clip,
            asset,
            src_in,
            speed,
            ..
        } = &x.kind
        else {
            continue;
        };
        let a = &p.assets[asset];
        let r = reel(a);
        let track = if a.media.audio.is_some() { "B" } else { "V" };
        let s_in = frames(*src_in, fps);
        let s_out = s_in + frames(speed.src(fps.frames_to_time(x.frames)), fps);
        // A dissolve into this clip: the previous clip is held from where the dissolve begins.
        let dissolve = i.checked_sub(1).and_then(|j| match &layout[j].kind {
            PlacedKind::Transition { from, kind, .. } => Some((layout[j].frames, from, *kind)),
            _ => None,
        });
        // A dissolve out of this clip ends its own event early (the next event holds it).
        let tail = match layout.get(i + 1).map(|t| &t.kind) {
            Some(PlacedKind::Transition { .. }) => layout[i + 1].frames,
            _ => 0,
        };
        let rec_in = rec0 + x.start;
        let mut comment = vec![source_name(a)];
        if !speed.is_one() {
            comment.insert(
                0,
                format!(
                    "M2   {r}       {:05.1}                {}",
                    a.media
                        .video
                        .as_ref()
                        .map(|v| v.rate.num as f64 / v.rate.den as f64)
                        .unwrap_or(base as f64)
                        * speed.as_f64(),
                    tc(s_in, base)
                ),
            );
        }
        comment.push(format!("* CINECUT CLIP: {clip}"));
        let c = &p.clips[clip];
        comment.extend(
            c.fx.iter()
                .map(|u| format!("* CINECUT EFFECT: {}", u.call())),
        );
        if let Some((_, _, kind)) = dissolve.filter(|d| d.2 != TransitionKind::Dissolve) {
            // CMX 3600 has no dips or slides; the event keeps its timing as a dissolve.
            comment.push(format!(
                "* CINECUT TRANSITION: {} (written as a dissolve)",
                kind.name()
            ));
        }
        match dissolve {
            Some((d, from, _)) => {
                let prev = &p.clips[from];
                let prev_reel = p.assets.get(&prev.asset).map_or("AX", reel);
                let prev_placed = layout
                    .iter()
                    .find(|y| matches!(&y.kind, PlacedKind::Clip { clip, .. } if clip == from));
                let held = prev_placed.map_or(0, |y| {
                    frames(prev.src_in, fps)
                        + frames(prev.speed.src(fps.frames_to_time(y.frames - d)), fps)
                });
                let lines = [
                    format!(
                        "{prev_reel}       {track:<5} C        {} {} {} {}",
                        tc(held, base),
                        tc(held, base),
                        tc(rec_in, base),
                        tc(rec_in, base)
                    ),
                    format!(
                        "{r}       {track:<5} D    {d:03} {} {} {} {}",
                        tc(s_in, base),
                        tc(s_out - tail, base),
                        tc(rec_in, base),
                        tc(rec_in + x.frames - tail, base)
                    ),
                ];
                event(&mut out, &lines, &comment);
            }
            None => {
                let line = format!(
                    "{r}       {track:<5} C        {} {} {} {}",
                    tc(s_in, base),
                    tc(s_out - tail, base),
                    tc(rec_in, base),
                    tc(rec_in + x.frames - tail, base)
                );
                event(&mut out, &[line], &comment);
            }
        }
    }
    // CMX3600 has one channel field for music: only A2 is written (other audio tracks are a
    // loss of the format).
    for x in p
        .audio_layout()
        .into_iter()
        .filter(|x| x.track == crate::project::AUDIO_TRACK)
    {
        let a = &p.assets[&x.asset];
        let (rin, rout) = (frames(x.start, fps), frames(x.end, fps));
        let s_in = frames(x.src_in, fps);
        let line = format!(
            "{}       A2    C        {} {} {} {}",
            reel(a),
            tc(s_in, base),
            tc(s_in + (rout - rin), base),
            tc(rec0 + rin, base),
            tc(rec0 + rout, base)
        );
        event(
            &mut out,
            &[line],
            &[source_name(a), format!("* CINECUT CLIP: {}", x.clip)],
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Asset, AudioInfo, Clip, Item, MediaInfo, TransitionKind, VideoInfo};

    fn project() -> Project {
        let mut p = Project::new("Cut");
        p.settings.fps = Rate::fps(30);
        p.assets.insert(
            "a".into(),
            Asset {
                id: "a".into(),
                path: "/m/a.mp4".into(),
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
                    audio: Some(AudioInfo {
                        codec: "aac".into(),
                        sample_rate: 48000,
                        channels: 2,
                        layout: None,
                        duration: None,
                    }),
                    audio_streams: 1,
                },
            },
        );
        for (id, from) in [("c1", 1), ("c2", 10), ("c3", 20)] {
            p.clips.insert(
                id.into(),
                Clip::new(id, "a", Time::from_secs(from), Time::from_secs(from + 2)),
            );
        }
        p.main_track_mut().items = vec![
            Item::Clip { clip: "c1".into() },
            Item::Gap {
                duration: Time::from_secs(1),
            },
            Item::Clip { clip: "c2".into() },
            Item::Transition {
                kind: TransitionKind::Dissolve,
                duration: Time::from_millis(500),
            },
            Item::Clip { clip: "c3".into() },
        ];
        p
    }

    #[test]
    fn cuts_gaps_and_dissolves() {
        let edl = to_edl(&project());
        let events: Vec<&str> = edl.lines().filter(|l| l.starts_with('0')).collect();
        assert_eq!(
            events,
            vec![
                "001  AX       B     C        00:00:01:00 00:00:03:00 01:00:00:00 01:00:02:00",
                // c2 ends where the dissolve starts; the gap is a jump in record time.
                "002  AX       B     C        00:00:10:00 00:00:11:15 01:00:03:00 01:00:04:15",
                // c2 is held from 00:00:11:15 for 15 frames while c3 comes in.
                "003  AX       B     C        00:00:11:15 00:00:11:15 01:00:04:15 01:00:04:15",
                "003  AX       B     D    015 00:00:20:00 00:00:22:00 01:00:04:15 01:00:06:15",
            ]
        );
        assert!(edl.starts_with("TITLE: Cut\nFCM: NON-DROP FRAME\n"));
        assert!(edl.contains("* FROM CLIP NAME: a.mp4"));
    }
}

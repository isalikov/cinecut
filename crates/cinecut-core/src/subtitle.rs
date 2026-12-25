//! Subtitles: cues in timeline time, read from SubRip (`.srt`) / WebVTT (`.vtt`) text or built
//! from transcript words, and written back as either format. Pure functions, no I/O.

use crate::project::{PlacedKind, Project, TitlePos};
use crate::time::Time;
use crate::transcript::Word;
use serde::{Deserialize, Serialize};

/// Subtitle line length (characters) and line count readers handle comfortably; longer cues
/// trigger `SUBTITLE_OVERFLOW`, and cues built from words stay within them.
pub const MAX_LINE_CHARS: usize = 42;
pub const MAX_LINES: usize = 2;
/// Reading speed limit in characters per second (spaces included).
pub const MAX_CPS: f64 = 20.0;
/// Longest cue built from words.
pub const MAX_CUE: Time = Time(4_233_600_000);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    /// Timeline time `[start, end)`.
    pub start: Time,
    pub end: Time,
    /// Lines separated by `\n`.
    pub text: String,
}

/// Where cues come from: a file read at evaluation, or transcripts (rebuilt after every edit
/// so they follow the cut).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleSource {
    File {
        path: String,
        offset: Time,
    },
    /// Transcripts of these assets (all V1 assets when empty).
    Transcripts {
        assets: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Subtitles {
    pub source: SubtitleSource,
    pub cues: Vec<Cue>,
    /// Draw the cues into renders (otherwise they are only exported).
    pub burn: bool,
    pub pos: TitlePos,
    #[serde(flatten)]
    pub style: crate::text::TextStyle,
}

/// Written in the field order of format 1 (`size` before `pos`): `Project::content_id` hashes
/// the JSON, and the undo history next to a project file is found by that id.
impl Serialize for Subtitles {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Fields<'a> {
            source: &'a SubtitleSource,
            cues: &'a [Cue],
            burn: bool,
            size: f64,
            pos: TitlePos,
            color: [u8; 4],
            bg: Option<[u8; 4]>,
            #[serde(flatten)]
            look: &'a crate::text::TextLook,
        }
        Fields {
            source: &self.source,
            cues: &self.cues,
            burn: self.burn,
            size: self.style.size,
            pos: self.pos,
            color: self.style.color,
            bg: self.style.bg,
            look: &self.style.look,
        }
        .serialize(s)
    }
}

/// `HH:MM:SS,mmm` / `HH:MM:SS.mmm` / `MM:SS.mmm` (WebVTT short form).
fn parse_stamp(s: &str) -> Option<Time> {
    let s = s.trim().replace(',', ".");
    let parts: Vec<&str> = s.split(':').collect();
    let (h, m, sec) = match parts.as_slice() {
        [h, m, sec] => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?, *sec),
        [m, sec] => (0, m.parse::<i64>().ok()?, *sec),
        _ => return None,
    };
    let secs = Time::parse_secs(sec).ok()?;
    if !(0..60).contains(&m) || secs >= Time::from_secs(60) || h < 0 {
        return None;
    }
    Some(Time::from_secs(h * 3600 + m * 60).saturating_add(secs))
}

/// Remove markup the renderer does not draw: `<i>`, `<b>`, `<font …>`, `<c.x>`, `{\an8}`.
fn strip_markup(line: &str) -> String {
    let mut out = String::new();
    let mut depth_angle = false;
    let mut depth_brace = false;
    for c in line.chars() {
        match c {
            '<' => depth_angle = true,
            '>' if depth_angle => depth_angle = false,
            '{' => depth_brace = true,
            '}' if depth_brace => depth_brace = false,
            _ if depth_angle || depth_brace => {}
            _ => out.push(c),
        }
    }
    out.trim().to_string()
}

/// Cues of a SubRip or WebVTT document (the format is recognized per cue by the `-->` line;
/// numeric counters, `WEBVTT` headers, `NOTE`/`STYLE` blocks and cue settings are skipped).
pub fn parse(text: &str) -> Result<Vec<Cue>, String> {
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut cues = Vec::new();
    for (bi, block) in text.split("\n\n").enumerate() {
        let lines: Vec<&str> = block.lines().filter(|l| !l.trim().is_empty()).collect();
        let Some(ti) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let (a, b) = lines[ti]
            .split_once("-->")
            .ok_or_else(|| format!("cue {}: no '-->'", bi + 1))?;
        let b = b.split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (parse_stamp(a), parse_stamp(b)) else {
            return Err(format!(
                "cue {}: invalid time line '{}'",
                bi + 1,
                lines[ti].trim()
            ));
        };
        let body: Vec<String> = lines[ti + 1..]
            .iter()
            .map(|l| strip_markup(l))
            .filter(|l| !l.is_empty())
            .collect();
        if body.is_empty() {
            continue;
        }
        cues.push(Cue {
            start,
            end,
            text: body.join("\n"),
        });
    }
    if cues.is_empty() && !text.trim().is_empty() {
        return Err("no cues found (expected SubRip or WebVTT: 'start --> end' lines)".into());
    }
    Ok(cues)
}

fn stamp(t: Time, sep: char) -> String {
    let ms = t.millis().max(0);
    format!(
        "{:02}:{:02}:{:02}{sep}{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// SubRip text of `cues`, shifted by `-origin` (cues before it are dropped, cut at `end`).
pub fn to_srt(cues: &[Cue], origin: Time, end: Time) -> String {
    let mut out = String::new();
    for (i, c) in shifted(cues, origin, end).iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            stamp(c.start, ','),
            stamp(c.end, ','),
            c.text
        ));
    }
    out
}

/// WebVTT text of `cues`, shifted like `to_srt`.
pub fn to_vtt(cues: &[Cue], origin: Time, end: Time) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for c in shifted(cues, origin, end) {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            stamp(c.start, '.'),
            stamp(c.end, '.'),
            c.text
        ));
    }
    out
}

fn shifted(cues: &[Cue], origin: Time, end: Time) -> Vec<Cue> {
    cues.iter()
        .filter(|c| c.end > origin && c.start < end)
        .map(|c| Cue {
            start: c.start.max(origin).saturating_sub(origin),
            end: c.end.min(end).saturating_sub(origin),
            text: c.text.clone(),
        })
        .collect()
}

/// Words of `transcripts` (asset id -> words) heard on V1, in timeline time: each unmuted
/// clip's words shifted to its position (and scaled by its speed) and cut to its span.
pub fn timeline_words(p: &Project, transcripts: &[(String, Vec<Word>)]) -> Vec<Word> {
    let fps = p.settings.fps;
    let mut out = Vec::new();
    for placed in p.layout() {
        let PlacedKind::Clip {
            clip,
            asset,
            src_in,
            src_out,
            speed,
        } = &placed.kind
        else {
            continue;
        };
        if p.clips.get(clip).is_some_and(|c| c.mute) {
            continue;
        }
        let Some((_, words)) = transcripts.iter().find(|(a, _)| a == asset) else {
            continue;
        };
        let tl0 = fps.frames_to_time(placed.start);
        let shift = |x: Time| tl0.saturating_add(speed.timeline(x.saturating_sub(*src_in)));
        for w in words
            .iter()
            .filter(|w| w.end > *src_in && w.start < *src_out)
        {
            out.push(Word {
                start: shift(w.start.max(*src_in)),
                end: shift(w.end.min(*src_out)),
                text: w.text.clone(),
                conf: w.conf,
            });
        }
    }
    out.sort_by_key(|w| w.start);
    out
}

/// Cues from timeline words: a cue ends at a pause of 0.5 s or more, after a sentence end, or
/// before it would exceed two lines of 42 characters or 6 s; lines break at spaces.
pub fn cues_from_words(words: &[Word]) -> Vec<Cue> {
    let pause = Time(352_800_000);
    let mut cues = Vec::new();
    let mut cur: Vec<&Word> = Vec::new();
    let flush = |cur: &mut Vec<&Word>, cues: &mut Vec<Cue>| {
        if let (Some(f), Some(l)) = (cur.first(), cur.last()) {
            let text: Vec<&str> = cur.iter().map(|w| w.text.as_str()).collect();
            cues.push(Cue {
                start: f.start,
                end: l.end,
                text: wrap(&text.join(" "), MAX_LINE_CHARS).join("\n"),
            });
        }
        cur.clear();
    };
    for w in words {
        if let (Some(first), Some(prev)) = (cur.first(), cur.last()) {
            let text: Vec<&str> = cur
                .iter()
                .map(|x| x.text.as_str())
                .chain([w.text.as_str()])
                .collect();
            let fits = wrap(&text.join(" "), MAX_LINE_CHARS).len() <= MAX_LINES;
            if w.start.saturating_sub(prev.end) >= pause
                || !fits
                || w.end.saturating_sub(first.start) > MAX_CUE
            {
                flush(&mut cur, &mut cues);
            }
        }
        cur.push(w);
        if w.text.ends_with(['.', '?', '!']) {
            flush(&mut cur, &mut cues);
        }
    }
    flush(&mut cur, &mut cues);
    cues
}

/// Greedy line wrap at spaces (a longer single word stays on its own line).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for para in text.split('\n') {
        let mut cur = String::new();
        for word in para.split_whitespace() {
            if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
                lines.push(std::mem::take(&mut cur));
            }
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(word);
        }
        lines.push(cur);
    }
    lines
}

/// Why a cue is hard to read, if it is: too many lines, a line too long, or too fast.
pub fn overflow(c: &Cue) -> Option<String> {
    let lines: Vec<&str> = c.text.lines().collect();
    let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let chars: usize =
        lines.iter().map(|l| l.chars().count()).sum::<usize>() + lines.len().saturating_sub(1);
    let secs = c.end.saturating_sub(c.start).as_secs_f64();
    let cps = if secs > 0.0 {
        chars as f64 / secs
    } else {
        f64::INFINITY
    };
    if lines.len() > MAX_LINES {
        Some(format!("{} lines (at most {MAX_LINES})", lines.len()))
    } else if longest > MAX_LINE_CHARS {
        Some(format!(
            "a line of {longest} characters (at most {MAX_LINE_CHARS})"
        ))
    } else if cps > MAX_CPS {
        Some(format!(
            "{cps:.0} characters per second (at most {MAX_CPS:.0})"
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Time {
        Time::parse_secs(x).unwrap()
    }

    const SRT: &str = "\u{feff}1\r\n00:00:01,500 --> 00:00:03,000\r\n<i>Hello</i> there\r\n\r\n2\r\n00:00:04,000 --> 00:00:06,250\r\n{\\an8}Second\r\nline two\r\n";
    const VTT: &str = "WEBVTT\n\nNOTE written by hand\n\nintro\n00:01.500 --> 00:03.000 align:start position:10%\nHello there\n\n00:00:04.000 --> 00:00:06.250\nSecond\nline two\n";

    /// The JSON (and so `content_id`) of subtitles and titles without newer parameters is
    /// byte for byte what 0.4.1 wrote.
    #[test]
    fn style_fields_keep_their_place_in_the_json() {
        let subs = r#"{"source":{"transcripts":{"assets":[]}},"cues":[],"burn":true,"size":0.055,"pos":"bottom","color":[255,255,255,255],"bg":null}"#;
        let st: Subtitles = serde_json::from_str(subs).unwrap();
        assert_eq!(serde_json::to_string(&st).unwrap(), subs);
        let title = r#"{"id":"t","text":"Hi","dur":705600000,"pos":{"at":{"x":0.5,"y":0.9}},"size":0.07,"color":[255,214,10,255],"bg":[0,0,0,128],"fade_in":0,"fade_out":0}"#;
        let t: crate::project::Title = serde_json::from_str(title).unwrap();
        assert_eq!(serde_json::to_string(&t).unwrap(), title);
    }

    #[test]
    fn parses_srt_and_vtt_alike() {
        let a = parse(SRT).unwrap();
        let b = parse(VTT).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 2);
        assert_eq!(
            (a[0].start, a[0].end, a[0].text.as_str()),
            (s("1.5"), s("3"), "Hello there")
        );
        assert_eq!(a[1].text, "Second\nline two");
        assert!(
            parse("1\n00:00:01,000 -> 00:00:02,000\nx")
                .unwrap_err()
                .contains("no cues")
        );
        assert!(
            parse("1\n00:00:61,000 --> 00:00:62,000\nx")
                .unwrap_err()
                .contains("invalid time")
        );
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn writes_srt_and_vtt_and_shifts_ranges() {
        let cues = parse(SRT).unwrap();
        let srt = to_srt(&cues, Time::ZERO, Time(i64::MAX));
        assert_eq!(
            srt,
            "1\n00:00:01,500 --> 00:00:03,000\nHello there\n\n2\n00:00:04,000 --> 00:00:06,250\nSecond\nline two\n\n"
        );
        assert_eq!(parse(&srt).unwrap(), cues, "round trip");
        let vtt = to_vtt(&cues, s("2"), s("5"));
        assert_eq!(
            vtt,
            "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nHello there\n\n00:00:02.000 --> 00:00:03.000\nSecond\nline two\n\n"
        );
    }

    #[test]
    fn cues_from_words_respect_pauses_sentences_and_length() {
        let w = |a: &str, b: &str, t: &str| Word {
            start: s(a),
            end: s(b),
            text: t.into(),
            conf: None,
        };
        let words = vec![
            w("0", "0.4", "Hello"),
            w("0.4", "0.9", "there."),
            w("1", "1.3", "This"),
            w("1.3", "1.6", "goes"),
            w("3", "3.5", "after"),
            w("3.5", "4", "a"),
            w("4", "4.5", "pause"),
        ];
        let cues = cues_from_words(&words);
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["Hello there.", "This goes", "after a pause"]);
        assert_eq!((cues[1].start, cues[1].end), (s("1"), s("1.6")));
        // Long runs split before two lines of 42 characters.
        let long: Vec<Word> = (0..40)
            .map(|i| {
                w(
                    &format!("{}", i as f64 * 0.3),
                    &format!("{}", i as f64 * 0.3 + 0.3),
                    "wordy",
                )
            })
            .collect();
        let cues = cues_from_words(&long);
        assert!(cues.len() >= 3);
        assert!(cues.iter().all(
            |c| c.text.lines().count() <= 2 && c.text.lines().all(|l| l.chars().count() <= 42)
        ));
        assert!(cues.iter().all(|c| overflow(c).is_none()), "{cues:?}");
    }

    #[test]
    fn overflow_reasons() {
        let c = |text: &str, secs: &str| Cue {
            start: Time::ZERO,
            end: s(secs),
            text: text.into(),
        };
        assert!(overflow(&c("short", "2")).is_none());
        assert!(overflow(&c("a\nb\nc", "5")).unwrap().contains("3 lines"));
        assert!(
            overflow(&c(&"x".repeat(50), "10"))
                .unwrap()
                .contains("50 characters")
        );
        assert!(
            overflow(&c("forty characters of text in one second!!", "1"))
                .unwrap()
                .contains("characters per second")
        );
    }
}

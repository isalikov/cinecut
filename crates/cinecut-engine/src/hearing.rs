//! Checked speech in the engine: `inspect q=transcript verify=true`, its cache, and the lint
//! that compares subtitles with it.
//!
//! A check recognises one source range several times and says for each word how many passes
//! agree (`cinecut_core::hearing`). It runs only when asked for; the lint reads cached checks
//! and never starts one.
//!
//! **How a cue is compared.** Every check of the V1 clips under a cue is mapped to timeline
//! time and lined up with the words of the cue, in order. A word is fine when
//! all checks that have it with room around it confirm it; when all have it at their edge, all of
//! those must. Checking other ranges until one agrees would be choosing. A word that is only one of several readings, or that no pass heard, is reported —
//! the latter only where the checks leave no room for it to have been said elsewhere: sound
//! that was not checked, a place without V1 sound, a word just behind a cut, or the word itself, heard by a pass outside the checked range at that place of the cue.

use crate::cache::Cache;
use crate::{Engine, InspectReq, Reply, watch};
use cinecut_core::hearing::{HEARING_VERSION, Hearing, Pass, Slot, agree};
use cinecut_core::project::{PlacedKind, Project};
use cinecut_core::subtitle::{Cue, SubtitleSource};
use cinecut_core::time::{Speed, Time};
use cinecut_core::transcript::tokens;
use cinecut_core::validate::{Diagnostic, Severity};
use cinecut_media::CancelToken;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Longest range of one check: with 2.5 s of context on both sides it fills the 30 s window
/// of whisper models.
pub const MAX_CHECK: Time = Time(25 * cinecut_core::time::FLICKS);
/// Shortest range of one check; less holds no word.
pub const MIN_CHECK: Time = Time(cinecut_core::time::FLICKS / 5);
/// The call, for messages about how to use it.
pub(crate) const EXAMPLE: &str =
    "inspect(q=\"transcript\", id=\"a\", from=12.1, to=15.4, verify=true)";

/// Passes that must hear speech before any word can be confirmed.
const MIN_HEARD: usize = 3;

const fn ms(n: i64) -> Time {
    Time(cinecut_core::time::FLICKS / 1000 * n)
}

/// Subtitles may be this far from the words they show, in timeline time.
const DRIFT: Time = ms(500);
/// The first and last words of a cue may be found this far from it in timeline time: then the cue
/// is badly timed or the model misplaced them, and "nothing there" would be wrong.
const FAR: Time = ms(1500);
/// Word times may be this far off at the cuts of a clip, in source time.
const SLACK: Time = ms(300);
/// A check speaks for a word at least this far from both ends of its range; nearer to an end the
/// word may be cut or lack context. A little under the 0.5 s the calls ask for, because word
/// times differ between checks.
const ROOM: Time = ms(400);
/// Unchecked sound shorter than this holds no word.
const HOLE: Time = ms(300);
/// Sound this close to a checked range was heard by the passes with wide context.
const CONTEXT: Time = ms(2000);
/// Word times are about this exact: a word whose middle is less than this behind a cut may be
/// heard or not, one further away is cut out. In source time.
const ROUGH: Time = ms(100);
/// No pass hears words further than this from its range.
const REACH: Time = ms(3000);

fn midpoint(a: Time, b: Time) -> Time {
    Time(a.0 + (b.0 - a.0) / 2)
}

/// Seconds as they are written in a call: `12.1`.
fn secs(t: Time) -> String {
    t.short().trim_end_matches('s').to_string()
}

/// The words of a text as they are compared: lower case, no punctuation, ё as е.
fn folded(text: &str) -> Vec<String> {
    tokens(text)
        .into_iter()
        .map(|t| t.replace('ё', "е"))
        .collect()
}

/// Confirmed, but by no more than half of all passes: the others heard no speech at all.
fn thin(slot: &Slot, passes: usize) -> bool {
    slot.confirmed.is_some() && slot.agreed * 2 <= passes
}

/// Confirmed, although a pass heard another word here.
fn disputed(slot: &Slot) -> bool {
    let words = slot.variants.iter().filter(|v| !v.text.is_empty()).count();
    slot.confirmed.is_some() && words > 1
}

/// Not confirmed, and most passes that heard speech have no word here.
fn stray(slot: &Slot) -> bool {
    let silent = slot.variants.iter().find(|v| v.text.is_empty());
    slot.confirmed.is_none() && silent.is_some_and(|v| v.passes * 2 > slot.heard)
}

/// A slot in a reading: the confirmed word, `[? a 3 | b 2 | (nothing) 1]` for rivals, or
/// `(? a 1)` for a word that most passes do not have.
fn show(slot: &Slot) -> String {
    if let Some(word) = &slot.confirmed {
        return word.clone();
    }
    let stray = stray(slot);
    let variants: Vec<String> = slot
        .variants
        .iter()
        .filter(|v| !(stray && v.text.is_empty()))
        .map(|v| {
            let text = if v.text.is_empty() {
                "(nothing)"
            } else {
                &v.text
            };
            format!("{text} {}", v.passes)
        })
        .collect();
    let list = variants.join(" | ");
    if stray {
        format!("(? {list})")
    } else {
        format!("[? {list}]")
    }
}

fn reading(h: &Hearing) -> String {
    let count = h.passes.len();
    let slot = |s: &Slot| {
        if thin(s, count) || disputed(s) {
            format!("{}{{{} of {count}}}", show(s), s.agreed)
        } else {
            show(s)
        }
    };
    h.slots.iter().map(slot).collect::<Vec<_>>().join(" ")
}

/// Passes that recognised words in the range. (`Slot::heard` also counts passes that only
/// invented something: they vote against every word.)
fn speaking(h: &Hearing) -> usize {
    let spoke = |p: &&Pass| {
        p.words.iter().any(|w| {
            let at = midpoint(w.start, w.end);
            at >= h.from && at < h.to && !tokens(&w.text).is_empty()
        })
    };
    let agreed = h.slots.iter().map(|s| s.agreed).max().unwrap_or(0);
    h.passes.iter().filter(spoke).count().max(agreed)
}

/// Words of one pass; those outside the range in parentheses.
fn pass_text(pass: &Pass, from: Time, to: Time) -> String {
    let mut parts: [Vec<&str>; 3] = Default::default();
    for w in &pass.words {
        let at = midpoint(w.start, w.end);
        let part = usize::from(at >= from) + usize::from(at >= to);
        parts[part].push(&w.text);
    }
    let [before, inside, after] = parts.map(|p| p.join(" "));
    let around = |text: String| (!text.is_empty()).then(|| format!("({text})"));
    let inside = if !inside.is_empty() {
        inside
    } else if pass.words.is_empty() && pass.dropped > 0 {
        return "(only invented words, dropped)".into();
    } else {
        "-".into()
    };
    let dropped =
        (pass.dropped > 0).then(|| format!("(+{} invented words, dropped)", pass.dropped));
    [around(before), Some(inside), around(after), dropped]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ")
}

/// What to do with a reading.
fn advice(h: &Hearing, heard: usize) -> String {
    let count = h.passes.len();
    let confirmed = h.slots.iter().filter(|s| s.confirmed.is_some()).count();
    let strays = h.slots.iter().filter(|s| stray(s)).count();
    let thin = h.slots.iter().filter(|s| thin(s, count)).count();
    let rivals = h.slots.len() - confirmed - strays;
    if h.slots.is_empty() {
        return "Leave this range without a caption, or ask the owner what is said.".into();
    }
    if heard < MIN_HEARD || confirmed == 0 {
        return "Nothing here can be captioned as heard: do not pick a variant, even one that fits the meaning. Ask the owner what is said, or leave the line without a caption.".into();
    }
    let mut t = if thin > 0 {
        let mut t = format!(
            "THIN SUPPORT: {thin} confirmed words marked {{3 of {count}}} rest on half of the passes, the rest heard no speech (typical over music and noise): listen to the place or ask the owner before captioning this line."
        );
        if rivals > 0 {
            t.push_str(" The word at [? ...] is unknown: never pick a variant.");
        }
        t
    } else if rivals > 0 {
        let mut t = String::from(
            "The word at [? ...] is unknown and breaks the line: never pick the variant that fits the meaning, and never join words across it. Caption only an unbroken run of confirmed words on one side of it, if it makes sense on its own; otherwise ask the owner, or leave the line without a caption.",
        );
        if strays > 0 {
            t.push_str(
                " Leave out (? ...), a word most passes did not hear; it does not break a run.",
            );
        }
        t
    } else if strays > 0 {
        "Caption the confirmed words in this order: no rewording, nothing added. Leave out (? ...), a word most passes did not hear; the words around it may be joined. Case and punctuation are yours.".into()
    } else {
        "Caption these words in this order: no rewording, nothing added. Case and punctuation are yours.".into()
    };
    if thin == 0 && rivals > 0 {
        t.push_str(" Case and punctuation are yours.");
    }
    t.push_str(" Agreement is not proof: all passes share one model and can share a mistake.");
    t
}

/// Confirmed words between unknown ones, with their source times in seconds: what one caption
/// may hold. A word that most passes do not have does not break a run.
fn runs(h: &Hearing) -> Vec<String> {
    h.slots
        .split(|s| s.confirmed.is_none() && !stray(s))
        .filter_map(|run| {
            let words: Vec<&Slot> = run.iter().filter(|s| s.confirmed.is_some()).collect();
            let (first, last) = (words.first()?, words.last()?);
            let text: Vec<&str> = words
                .iter()
                .filter_map(|s| s.confirmed.as_deref())
                .collect();
            Some(format!(
                "{:.2}-{:.2} {}",
                first.start.as_secs_f64(),
                last.end.as_secs_f64(),
                text.join(" ")
            ))
        })
        .collect()
}

fn describe(id: &str, h: &Hearing, computed: Option<u128>, ordinary: Option<&str>) -> String {
    let (count, heard) = (h.passes.len(), speaking(h));
    let confirmed = h.slots.iter().filter(|s| s.confirmed.is_some()).count();
    let strays = h.slots.iter().filter(|s| stray(s)).count();
    let mut t = format!(
        "checked speech of {id} {}-{}: {count} passes by {} ({})\n",
        h.from.clock_short(),
        h.to.clock_short(),
        h.model,
        match computed {
            Some(ms) => format!("took {ms} ms"),
            None => "cached".into(),
        }
    );
    if h.slots.is_empty() {
        t.push_str("NO SPEECH: no pass heard a word in this range");
    } else {
        t.push_str(&format!(
            "{}\nwords: {confirmed} confirmed, {} NOT confirmed [? word passes | ...]",
            reading(h),
            h.slots.len() - confirmed
        ));
        if strays > 0 {
            t.push_str(&format!(
                ", {strays} of them (? ...): most passes have no word there"
            ));
        }
        if h.slots.iter().any(disputed) {
            t.push_str(&format!(
                "; word{{n of {count}}}: confirmed by n passes, one heard another word"
            ));
        }
        t.push_str(&format!("; {heard} of {count} passes heard speech"));
        if heard < MIN_HEARD {
            t.push_str(&format!(
                " - fewer than the {MIN_HEARD} a word needs, so nothing is confirmed"
            ));
        }
    }
    let runs = runs(h);
    if !runs.is_empty() {
        t.push_str(&format!(
            "\nconfirmed, source seconds: {}",
            runs.join(" | ")
        ));
    }
    if let Some(text) = ordinary {
        t.push_str(&format!(
            "\nthe ordinary transcript (one run, weaker evidence) says: {text}"
        ));
    }
    let lines: Vec<String> = h
        .passes
        .iter()
        .map(|p| format!("  {}: {}", p.name, pass_text(p, h.from, h.to)))
        .collect();
    let outside = h.passes.iter().flat_map(|p| &p.words).any(|w| {
        let at = midpoint(w.start, w.end);
        at < h.from || at >= h.to
    });
    t.push_str(&format!(
        "\npasses{}:\n{}\n{}",
        if outside {
            " (words outside the range in parentheses)"
        } else {
            ""
        },
        lines.join("\n"),
        advice(h, heard)
    ));
    t
}

impl Engine {
    /// Recognise `[from, to)` of an asset several times and vote on every word. Cached per
    /// source content, model and range (in whole milliseconds, so that the times shown name the
    /// same check). Needs no transcript and makes none. Returns the time it took when it ran now.
    pub fn hearing(
        &self,
        id: &str,
        from: Time,
        to: Time,
        cancel: &CancelToken,
    ) -> Result<(Hearing, Option<u128>), String> {
        let a = self
            .project()
            .assets
            .get(id)
            .ok_or_else(|| format!("no asset '{id}'"))?;
        if a.media.audio.is_none() {
            return Err(format!("asset '{id}' has no audio stream"));
        }
        let (from, mut to) = (
            Time::from_millis(from.millis()),
            Time::from_millis(to.millis()),
        );
        let duration = a.audio_duration();
        if from < Time::ZERO || to <= from {
            return Err(format!(
                "from={} to={} is not a range: from must be 0 or more and before to",
                from.short(),
                to.short()
            ));
        }
        // A range read off a display may end a rounding step after the sound does.
        if to > duration && to <= duration.saturating_add(ms(100)) {
            to = Time((duration.0 / ms(1).0) * ms(1).0);
        }
        if to > duration {
            return Err(format!(
                "the range {}-{} runs past the sound of '{id}', which ends at {}",
                from.short(),
                to.short(),
                duration.short()
            ));
        }
        let length = to.saturating_sub(from);
        if length > MAX_CHECK {
            return Err(format!(
                "verify checks at most {} at once, this range is {}: make one call per spoken line, split at pauses (inspect q=transcript id={id} lists lines with their times)",
                MAX_CHECK.short(),
                length.short()
            ));
        }
        if length < MIN_CHECK {
            return Err(format!(
                "a range of {} is too short to hold a word (at least {}); give the whole line",
                length.max(Time::ZERO).short(),
                MIN_CHECK.short()
            ));
        }
        let transcriber = self
            .transcriber
            .as_ref()
            .ok_or_else(|| format!("transcription unavailable: {}", self.transcriber_err))?;
        let key = transcriber.key();
        if let Some(h) = self.cache.hearing(&a.fingerprint, key, from, to) {
            return Ok((h, None));
        }
        let t0 = std::time::Instant::now();
        let passes = transcriber
            .hear(Path::new(&a.path), from, to, duration, cancel)
            .map_err(|e| format!("speech check failed: {e}"))?;
        let h = Hearing {
            version: HEARING_VERSION,
            // Checks run without the voice activity detection that transcripts may use.
            model: transcriber
                .model()
                .split(" +vad ")
                .next()
                .unwrap_or_default()
                .to_string(),
            from,
            to,
            slots: agree(&passes, from, to),
            passes,
        };
        self.cache.put_hearing(&a.fingerprint, key, &h)?;
        Ok((h, Some(t0.elapsed().as_millis())))
    }

    /// `inspect q=transcript verify=true`.
    pub(crate) fn inspect_hearing(&self, req: &InspectReq, cancel: &CancelToken) -> Reply {
        let Some(id) = req.id.as_deref() else {
            return Reply::err(format!(
                "ERR verify=true needs id=<asset id>, from= and to=: {EXAMPLE}"
            ));
        };
        let (Some(from), Some(to)) = (&req.from, &req.to) else {
            return Reply::err(format!(
                "ERR verify=true needs both from= and to= (source time of one spoken line): {EXAMPLE}"
            ));
        };
        let fps = self.project().settings.fps;
        let (from, to) = match (watch::time_arg(from, fps), watch::time_arg(to, fps)) {
            (Ok(f), Ok(t)) => (f, t),
            (Err(e), _) | (_, Err(e)) => return Reply::err(format!("ERR {e}")),
        };
        let (h, computed) = match self.hearing(id, from, to, cancel) {
            Ok(x) => x,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        let ordinary = self.ordinary_text(id, &h);
        let text = describe(id, &h, computed, ordinary.as_deref());
        let time = |t: Time| t.as_secs_f64();
        let mut data = json!({
            "asset": id,
            "model": h.model,
            "from": time(h.from),
            "to": time(h.to),
            "reading": reading(&h),
            "confirmed": h.slots.iter().filter(|s| s.confirmed.is_some()).count(),
            "unconfirmed": h.slots.iter().filter(|s| s.confirmed.is_none()).count(),
            "thin": h.slots.iter().filter(|s| thin(s, h.passes.len())).count(),
            "heard": speaking(&h),
            "slots": h.slots.iter().map(|s| json!({
                "start": time(s.start),
                "end": time(s.end),
                "confirmed": s.confirmed,
                "agreed": s.agreed,
                "heard": s.heard,
                "thin": thin(s, h.passes.len()),
                "variants": s.variants,
            })).collect::<Vec<_>>(),
            "passes": h.passes.iter().map(|p| json!({
                "name": p.name,
                "dropped": p.dropped,
                "words": p.words.iter().map(|w| json!({
                    "start": time(w.start),
                    "end": time(w.end),
                    "text": w.text,
                    "conf": w.conf,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
        if let Some(t) = ordinary {
            data["transcript"] = Value::String(t);
        }
        Reply::ok(text).with_data(data)
    }

    /// What the cached ordinary transcript has in the range, when it differs from the
    /// confirmed words.
    fn ordinary_text(&self, id: &str, h: &Hearing) -> Option<String> {
        let t = self.cached_transcript(id)?;
        let words: Vec<&str> = t
            .words_in(h.from, h.to)
            .filter(|w| {
                let at = midpoint(w.start, w.end);
                at >= h.from && at < h.to
            })
            .map(|w| w.text.as_str())
            .collect();
        let text = words.join(" ");
        let confirmed: Vec<String> = h
            .slots
            .iter()
            .flat_map(|s| folded(s.confirmed.as_deref().unwrap_or("?unconfirmed")))
            .collect();
        if folded(&text) == confirmed {
            return None;
        }
        Some(if text.is_empty() {
            "(no words here)".into()
        } else {
            text
        })
    }
}

/// An unmuted V1 clip with sound: a source range and where the timeline plays it.
struct Span<'a> {
    asset: &'a str,
    src: (Time, Time),
    tl: (Time, Time),
    speed: Speed,
    /// Length of the source's sound.
    sound: Time,
}

impl Span<'_> {
    fn to_timeline(&self, t: Time) -> Time {
        let from_start = self.speed.timeline(t.saturating_sub(self.src.0));
        self.tl.0.saturating_add(from_start)
    }

    fn to_source(&self, t: Time) -> Time {
        let from_start = self.speed.src(t.saturating_sub(self.tl.0));
        self.src.0.saturating_add(from_start)
    }

    /// The clip plays `[a, b)` of its source, allowing for word times being a little off.
    fn plays(&self, a: Time, b: Time) -> bool {
        b > self.src.0.saturating_sub(SLACK) && a < self.src.1.saturating_add(SLACK)
    }

    /// `[a, b)` of the timeline lies in the checked range with room on both sides; the ends of
    /// the source need none.
    fn has_room(&self, h: &Hearing, (a, b): (Time, Time)) -> bool {
        let from = self.to_timeline(h.from.saturating_add(ROOM));
        let to = self.to_timeline(h.to.saturating_sub(ROOM));
        (h.from <= Time::ZERO || a >= from)
            && (h.to >= self.sound.saturating_sub(ms(100)) || b <= to)
            && if a < b {
                b > self.tl.0 && a < self.tl.1
            } else {
                // Nothing between two words, perhaps right at a cut.
                a >= self.tl.0 && b <= self.tl.1
            }
    }
}

fn spans(p: &Project) -> Vec<Span<'_>> {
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
        let Some(a) = p.assets.get(asset) else {
            continue;
        };
        if a.media.audio.is_none() || p.clips.get(clip).is_none_or(|c| c.mute) {
            continue;
        }
        out.push(Span {
            asset: &a.id,
            src: (*src_in, *src_out),
            tl: (
                fps.frames_to_time(placed.start),
                fps.frames_to_time(placed.end()),
            ),
            speed: *speed,
            sound: a.audio_duration(),
        });
    }
    out
}

type Checks<'a> = BTreeMap<&'a str, Vec<Hearing>>;

/// A part of a cue that no check covers.
struct Hole {
    tl: (Time, Time),
    /// V1 has sound here. Without it, a word of the cue may be said on another track.
    sound: bool,
    /// Close enough to a check that its wide passes heard it.
    near_check: bool,
}

/// How much of the V1 sound under a cue was checked.
#[derive(Clone, Copy, PartialEq)]
enum Cover {
    /// There is no sound.
    Silent,
    /// Some of it was not.
    Open,
    Checked,
}

/// Parts of the cue without sound or without a check, and how much of its sound has one.
fn holes(cue: &Cue, spans: &[Span], checks: &Checks) -> (Vec<Hole>, Cover) {
    let mut out = Vec::new();
    let (mut sound, mut open) = (0i64, 0i64);
    let mut silence = |from: Time, to: Time| {
        if to.saturating_sub(from) > HOLE {
            out.push(Hole {
                tl: (from, to),
                sound: false,
                near_check: false,
            });
        }
    };
    // In timeline order; they overlap in transitions.
    let mut at = cue.start;
    for s in spans
        .iter()
        .filter(|s| s.tl.1 > cue.start && s.tl.0 < cue.end)
    {
        silence(at, s.tl.0);
        at = at.max(s.tl.1);
    }
    silence(at, cue.end);
    for s in spans {
        let (a, b) = (cue.start.max(s.tl.0), cue.end.min(s.tl.1));
        if b <= a {
            continue;
        }
        sound += b.0 - a.0;
        let known: &[Hearing] = checks.get(s.asset).map_or(&[], |v| v);
        let mut hole = |from: Time, to: Time| {
            let tl = (s.to_timeline(from), s.to_timeline(to));
            open += (tl.1.0 - tl.0.0).max(0);
            if tl.1.saturating_sub(tl.0) > HOLE {
                let near_check = known.iter().any(|h| {
                    (from >= h.to && to <= h.to.saturating_add(CONTEXT))
                        || (to <= h.from && from >= h.from.saturating_sub(CONTEXT))
                });
                out.push(Hole {
                    tl,
                    sound: true,
                    near_check,
                });
            }
        };
        let (mut at, end) = (s.to_source(a), s.to_source(b));
        // Sorted by start.
        for h in known {
            if h.to <= at || h.from >= end {
                continue;
            }
            if h.from > at {
                hole(at, h.from);
            }
            at = h.to;
        }
        if at < end {
            hole(at, end);
        }
    }
    let cover = match sound {
        0 => Cover::Silent,
        _ if open > ms(100).0 => Cover::Open,
        _ => Cover::Checked,
    };
    (out, cover)
}

/// A slot at its place on the timeline.
struct Place<'a> {
    tl: (Time, Time),
    slot: &'a Slot,
    thin: bool,
}

/// A word that a pass heard outside the checked ranges, or that lies just behind a cut and may
/// be heard or not, at its place on the timeline.
struct Outside {
    /// A confirmed word further than `DRIFT` from the cue.
    far: bool,
    tl: (Time, Time),
    word: String,
}

/// The slots of all checks near a cue in timeline order, and the words that passes heard
/// outside the checked ranges. Where checks overlap, `first` (an asset and the index of its
/// check) goes before the others.
fn places<'a>(
    cue: &Cue,
    spans: &[Span],
    checks: &'a Checks,
    first: (&str, usize),
) -> (Vec<Place<'a>>, Vec<Outside>) {
    let mut out = Vec::new();
    let mut outside = Vec::new();
    let around = |tl: (Time, Time), by: Time| {
        tl.1 >= cue.start.saturating_sub(by) && tl.0 <= cue.end.saturating_add(by)
    };
    let near = |tl| around(tl, DRIFT);
    for s in spans.iter().filter(|s| around(s.tl, FAR)) {
        let Some(known) = checks.get(s.asset) else {
            continue;
        };
        // The part of the source that matters here, before any word is mapped.
        let lo = s.to_source(cue.start.saturating_sub(FAR).max(s.tl.0));
        let hi = s.to_source(cue.end.saturating_add(FAR).min(s.tl.1));
        let (lo, hi) = (lo.saturating_sub(SLACK), hi.saturating_add(SLACK));
        let within = |a: Time, b: Time| b >= lo && a <= hi;
        let is_first = |i: usize| first == (s.asset, i);
        let mut order: Vec<(usize, &Hearing)> = known
            .iter()
            .enumerate()
            .filter(|(_, h)| within(h.from.saturating_sub(REACH), h.to.saturating_add(REACH)))
            .collect();
        order.sort_by_key(|&(i, _)| !is_first(i));
        let order: Vec<&Hearing> = order.into_iter().map(|(_, h)| h).collect();
        let covered = |by: &[&Hearing], t: Time| by.iter().any(|h| t >= h.from && t < h.to);
        for (i, h) in order.iter().enumerate() {
            for slot in h.slots.iter().filter(|x| within(x.start, x.end)) {
                let tl = (s.to_timeline(slot.start), s.to_timeline(slot.end));
                if s.plays(slot.start, slot.end)
                    && around(tl, FAR)
                    && !covered(&order[..i], midpoint(slot.start, slot.end))
                {
                    let at = midpoint(slot.start, slot.end);
                    let played = at >= s.src.0 && at < s.src.1;
                    if !near(tl) {
                        let words = slot.confirmed.iter().filter(|_| played);
                        outside.extend(words.flat_map(|t| folded(t)).map(|word| Outside {
                            far: true,
                            tl,
                            word,
                        }));
                    } else if played {
                        out.push(Place {
                            tl,
                            slot,
                            thin: thin(slot, h.passes.len()),
                        });
                    } else if at >= s.src.0.saturating_sub(ROUGH)
                        && at < s.src.1.saturating_add(ROUGH)
                    {
                        let tl = (tl.0.saturating_sub(ROUGH), tl.1.saturating_add(ROUGH));
                        let texts = slot.variants.iter().map(|v| v.text.as_str());
                        let words = texts.chain(slot.confirmed.as_deref()).flat_map(folded);
                        outside.extend(words.map(|word| Outside {
                            far: false,
                            tl,
                            word,
                        }));
                    }
                }
            }
            let words = h.passes.iter().flat_map(|p| &p.words);
            for w in words.filter(|w| within(w.start, w.end)) {
                let tl = (s.to_timeline(w.start), s.to_timeline(w.end));
                if s.plays(w.start, w.end) && near(tl) && !covered(&order, midpoint(w.start, w.end))
                {
                    outside.extend(folded(&w.text).into_iter().map(|word| Outside {
                        far: false,
                        tl,
                        word,
                    }));
                }
            }
        }
    }
    out.sort_by_key(|x| x.tl);
    (out, outside)
}

/// A word of a cue that no check confirms, and what the passes heard in its place.
#[derive(Debug, Clone, PartialEq)]
struct Doubt {
    heard: Vec<String>,
    /// Checks that disagree about the word, or have it only at their edge.
    note: Option<String>,
    edge: bool,
}

impl Doubt {
    fn new(heard: Vec<String>) -> Doubt {
        Doubt {
            heard,
            note: None,
            edge: false,
        }
    }
}

/// What is known about one word of a cue.
#[derive(Debug, Clone, PartialEq)]
enum Verdict {
    /// It lies in unchecked sound, or may.
    Unjudged,
    Confirmed {
        thin: bool,
    },
    Doubted(Doubt),
}

/// Line up the words of a cue with `places` and judge each of them. Also returns where on the
/// timeline each word, or what was heard in its place, lies.
fn judge(
    cue: &Cue,
    words: &[String],
    places: &[Place],
    outside: &[Outside],
    holes: &[Hole],
) -> Vec<(Verdict, (Time, Time))> {
    // What can be matched, in order: each confirmed word, or an open slot with all its readings,
    // which takes as many words of the cue as it likes.
    struct Target {
        place: usize,
        open: bool,
        words: Vec<String>,
    }
    let mut targets: Vec<Target> = Vec::new();
    for (place, x) in places.iter().enumerate() {
        match &x.slot.confirmed {
            Some(text) => targets.extend(folded(text).into_iter().map(|w| Target {
                place,
                open: false,
                words: vec![w],
            })),
            None => targets.push(Target {
                place,
                open: true,
                words: x
                    .slot
                    .variants
                    .iter()
                    .flat_map(|v| folded(&v.text))
                    .collect(),
            }),
        }
    }
    // Longest common subsequence in which one confirmed word outweighs any number of open ones.
    let confirmed_weight = words.len() + 1;
    let gain = |w: usize, t: usize| {
        let target = &targets[t];
        target
            .words
            .contains(&words[w])
            .then_some(if target.open { 1 } else { confirmed_weight })
    };
    let width = targets.len() + 1;
    let mut best = vec![0usize; (words.len() + 1) * width];
    let through = |best: &[usize], w: usize, t: usize| {
        // An open slot may already have taken the previous word.
        let column = if targets[t].open { t + 1 } else { t };
        gain(w, t).map(|g| (best[w * width + column] + g, column))
    };
    for w in 0..words.len() {
        for t in 0..targets.len() {
            let skip = best[w * width + t + 1].max(best[(w + 1) * width + t]);
            let take = through(&best, w, t).map_or(0, |(score, _)| score);
            best[(w + 1) * width + t + 1] = skip.max(take);
        }
    }
    let mut matched: Vec<Option<usize>> = vec![None; words.len()];
    let (mut w, mut t) = (words.len(), targets.len());
    while w > 0 && t > 0 {
        let here = best[w * width + t];
        match through(&best, w - 1, t - 1) {
            Some((score, column)) if score == here => {
                matched[w - 1] = Some(t - 1);
                w -= 1;
                t = column;
            }
            _ if best[(w - 1) * width + t] == here => w -= 1,
            _ => t -= 1,
        }
    }

    let place_of = |w: usize| matched[w].map(|t| targets[t].place);
    let whole = |place: usize| {
        (0..targets.len())
            .filter(|&t| targets[t].place == place && !targets[t].open)
            .all(|t| matched.contains(&Some(t)))
    };
    (0..words.len())
        .map(|w| {
            if let Some(t) = matched[w] {
                let place = &places[targets[t].place];
                let verdict = if targets[t].open {
                    Verdict::Doubted(Doubt::new(vec![show(place.slot)]))
                } else {
                    Verdict::Confirmed { thin: place.thin }
                };
                return (verdict, place.tl);
            }
            // Between the nearest matched words, or the ends of the cue.
            let before = (0..w).rev().find_map(place_of);
            let after = (w + 1..words.len()).find_map(place_of);
            let from = before.map_or(cue.start, |i| places[i].tl.1);
            let to = after.map_or(cue.end, |i| places[i].tl.0);
            // A slot next to the gap belongs to it when the cue has only part of its word.
            let start = before.map_or(0, |i| if whole(i) { i + 1 } else { i });
            let end = after.map_or(places.len(), |i| if whole(i) { i } else { i + 1 });
            let between = match before {
                Some(i) if before == after => i..i + 1,
                _ => start..end,
            };
            let rivals: Vec<&Place> = places[between]
                .iter()
                .filter(|x| {
                    let at = midpoint(x.tl.0, x.tl.1);
                    at >= cue.start && at < cue.end
                })
                .collect();
            let extent = (
                rivals.iter().map(|x| x.tl.0).min().unwrap_or(from),
                rivals.iter().map(|x| x.tl.1).max().unwrap_or(to),
            );
            let mut heard: Vec<String> = rivals.iter().map(|x| show(x.slot)).collect();
            heard.dedup();
            let mut unchecked = holes
                .iter()
                .filter(|h| h.tl.1 > from && h.tl.0 < to)
                .peekable();
            // A pass may have heard the word outside the checked ranges, but only where the cue
            // has it: the same word elsewhere is no excuse. Cues may be off at their ends.
            let open_from = before.map_or(from.saturating_sub(DRIFT), |_| from);
            let open_to = after.map_or(to.saturating_add(DRIFT), |_| to);
            let elsewhere = outside.iter().filter(|o| o.word == words[w]).any(|o| {
                if o.far {
                    heard.is_empty()
                        && (before.is_none() && o.tl.1 <= cue.start
                            || after.is_none() && o.tl.0 >= cue.end)
                } else {
                    o.tl.1 > open_from && o.tl.0 < open_to
                }
            }) || (unchecked.peek().is_some()
                && (heard.is_empty() || !unchecked.all(|h| h.near_check)));
            let verdict = if elsewhere {
                Verdict::Unjudged
            } else {
                Verdict::Doubted(Doubt::new(heard))
            };
            (verdict, extent)
        })
        .collect()
}

/// The text of a cue without what is not spoken: descriptions of sounds like `[music]` or
/// `(laughs)`, and speaker labels.
fn spoken(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find(['[', '(']) {
        let close = if rest[open..].starts_with('[') {
            ']'
        } else {
            ')'
        };
        let Some(len) = rest[open..].find(close) else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push(' ');
        rest = &rest[open + len + 1..];
    }
    out.push_str(rest);
    out.lines()
        .map(|line| speaker(line).map_or(line, |n| &line[n..]))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Length of a speaker label at the start of a line: `Anna:`, `- Speaker 1:`. Up to three words,
/// each a number or with a capital, then a colon and a space or the end.
fn speaker(line: &str) -> Option<usize> {
    let end = line.find(':')? + 1;
    let name = line[..end - 1].trim_start_matches(|c: char| c.is_whitespace() || "-–—".contains(c));
    let words: Vec<&str> = name.split_whitespace().collect();
    let first = name.chars().next()?;
    (first.is_uppercase()
        && words.len() <= 3
        && words
            .iter()
            .all(|w| w.starts_with(|c: char| c.is_uppercase() || c.is_numeric()))
        && line[end..].chars().next().is_none_or(char::is_whitespace))
    .then_some(end)
}

/// What the checks say about one cue.
#[derive(Default)]
struct Findings {
    /// The unconfirmed words: `"chip" (passes heard: [? chip 3 | ship 3])`.
    doubts: Vec<String>,
    /// One of them was only heard at the edge of the checks, so a wider check can decide.
    edge: bool,
    /// Words of the cue; sounds described in brackets are none.
    words: usize,
    /// Words that lie in unchecked sound, or may.
    unjudged: usize,
    /// Confirmed words with thin support.
    thin: usize,
}

/// One verdict from those of several checks: any dispute wins, so that checking other ranges
/// until one agrees changes nothing.
fn combine(list: Vec<(Verdict, &Hearing)>, at_edge: bool) -> Verdict {
    let ranges = |doubted: bool| {
        list.iter()
            .filter(|(v, _)| matches!(v, Verdict::Doubted(_)) == doubted)
            .map(|(_, h)| format!("{}-{}", secs(h.from), secs(h.to)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let doubt = list.iter().find_map(|(v, _)| match v {
        Verdict::Doubted(d) => Some(d.clone()),
        _ => None,
    });
    let Some(doubt) = doubt else {
        let thin = |v: &Verdict| matches!(v, Verdict::Confirmed { thin: true });
        return if list.is_empty() {
            Verdict::Unjudged
        } else {
            Verdict::Confirmed {
                thin: list.iter().any(|(v, _)| thin(v)),
            }
        };
    };
    let (yes, no) = (ranges(false), ranges(true));
    let note = if at_edge {
        Some(format!(
            "only at the edge of the checked range {no}, where words are cut: a range 0.5 s wider on both sides decides"
        ))
    } else if yes.is_empty() {
        None
    } else {
        Some(format!(
            "checks disagree: source {yes} confirms it, {no} does not"
        ))
    };
    Verdict::Doubted(Doubt {
        note,
        edge: at_edge,
        ..doubt
    })
}

fn compare(cue: &Cue, spans: &[Span], checks: &Checks, holes: &[Hole]) -> Findings {
    let text = spoken(&cue.text);
    let raw: Vec<&str> = text.split_whitespace().collect();
    let (owner, words): (Vec<usize>, Vec<String>) = raw
        .iter()
        .enumerate()
        .flat_map(|(i, w)| folded(w).into_iter().map(move |t| (i, t)))
        .unzip();
    // Checks that reach the cue; where they overlap, each gets its turn to go first.
    let mut turns: BTreeSet<(&str, usize)> = BTreeSet::new();
    for s in spans
        .iter()
        .filter(|s| s.tl.1 > cue.start && s.tl.0 < cue.end)
    {
        let (a, b) = (
            s.to_source(cue.start.max(s.tl.0)),
            s.to_source(cue.end.min(s.tl.1)),
        );
        for (i, h) in checks.get(s.asset).into_iter().flatten().enumerate() {
            if h.to > a && h.from < b {
                turns.insert((s.asset, i));
            }
        }
    }
    // Per word: what the checks say that have it with room, and those with the word at their edge.
    let mut firm: Vec<Vec<(Verdict, &Hearing)>> = vec![Vec::new(); words.len()];
    let mut edge = firm.clone();
    // Checks that lie elsewhere under the cue and only pass on what others say.
    let mut far = firm.clone();
    for (asset, i) in turns {
        let h = &checks[asset][i];
        let (places, outside) = places(cue, spans, checks, (asset, i));
        let new = judge(cue, &words, &places, &outside, holes);
        for (w, (verdict, extent)) in new.into_iter().enumerate() {
            let room = spans
                .iter()
                .any(|s| s.asset == asset && s.has_room(h, extent));
            let touches = spans.iter().any(|s| {
                s.asset == asset
                    && s.to_timeline(h.from) <= extent.1
                    && s.to_timeline(h.to) >= extent.0
            });
            if verdict != Verdict::Unjudged {
                let list = match (room, touches) {
                    (true, _) => &mut firm,
                    (_, true) => &mut edge,
                    _ => &mut far,
                };
                list[w].push((verdict, h));
            }
        }
    }
    // Checks with room decide; those that have the word at their edge count only when there is
    // no other. Either way all of them have to confirm it.
    let verdicts: Vec<Verdict> = firm
        .into_iter()
        .zip(edge.into_iter().zip(far))
        .map(|(firm, (edge, far))| {
            if !firm.is_empty() {
                combine(firm, false)
            } else {
                combine(if edge.is_empty() { far } else { edge }, true)
            }
        })
        .collect();
    let mut out = Findings {
        words: words.len(),
        ..Findings::default()
    };
    for v in &verdicts {
        match v {
            Verdict::Unjudged => out.unjudged += 1,
            Verdict::Confirmed { thin } => out.thin += usize::from(*thin),
            Verdict::Doubted(d) => out.edge |= d.edge,
        }
    }
    // Neighbouring words with the same doubt are reported together.
    let mut runs: Vec<(Vec<usize>, Doubt)> = Vec::new();
    let mut last = None;
    for (i, v) in verdicts.into_iter().enumerate() {
        let Verdict::Doubted(doubt) = v else {
            continue;
        };
        match runs.last_mut() {
            Some((owners, d)) if last == i.checked_sub(1) && last.is_some() && *d == doubt => {
                if owners.last() != Some(&owner[i]) {
                    owners.push(owner[i]);
                }
            }
            _ => runs.push((vec![owner[i]], doubt)),
        }
        last = Some(i);
    }
    out.doubts = runs
        .into_iter()
        .map(|(owners, d)| {
            let text: Vec<&str> = owners.iter().map(|&i| raw[i]).collect();
            format!(
                "\"{}\" (passes heard: {}{})",
                text.join(" ")
                    .trim_matches(|c: char| !c.is_alphanumeric())
                    .trim(),
                if d.heard.is_empty() {
                    "nothing there".to_string()
                } else {
                    d.heard.join(" ")
                },
                d.note.map(|t| format!("; {t}")).unwrap_or_default()
            )
        })
        .collect();
    out
}

/// The source range to check for a cue, as a call: a little wider than the cue, inside the
/// sound, and not longer than one check.
fn call_for(p: &Project, cue: &Cue, spans: &[Span], holes: &[Hole]) -> Option<String> {
    let shared = |s: &Span, (a, b): (Time, Time)| {
        b.min(s.tl.1).saturating_sub(a.max(s.tl.0)).max(Time::ZERO)
    };
    let s = spans
        .iter()
        .filter(|s| s.tl.1 > cue.start && s.tl.0 < cue.end)
        .max_by_key(|s| {
            // The clip with the most unchecked sound.
            let open = holes.iter().filter(|h| h.sound);
            (
                open.map(|h| shared(s, h.tl).0).sum::<i64>(),
                shared(s, (cue.start, cue.end)),
            )
        })?;
    let tenth = ms(100).0;
    let a = s
        .to_source(cue.start.max(s.tl.0))
        .saturating_sub(ms(500))
        .max(Time::ZERO);
    let b = s
        .to_source(cue.end.min(s.tl.1))
        .saturating_add(ms(500))
        .min(p.assets.get(s.asset)?.audio_duration());
    let a = Time(a.0 / tenth * tenth);
    let up = Time((b.0 + tenth - 1) / tenth * tenth);
    let b = up.min(a.saturating_add(MAX_CHECK));
    Some(format!(
        "inspect(q=\"transcript\", id=\"{}\", from={}, to={}, verify=true)",
        s.asset,
        secs(a),
        secs(b)
    ))
}

/// The V1 sound and the cached checks of its sources.
fn sources<'a>(p: &'a Project, cache: &Cache, key: &str) -> (Vec<Span<'a>>, Checks<'a>) {
    let spans = spans(p);
    let mut checks = Checks::new();
    for s in &spans {
        checks
            .entry(s.asset)
            .or_insert_with(|| cache.hearings(&p.assets[s.asset].fingerprint, key));
    }
    (spans, checks)
}

/// A line for the lint reply: how many cues were compared with speech checks, so that a lint
/// without findings does not pass for a comparison. `None` without cues over V1 sound.
pub(crate) fn coverage(p: &Project, cache: &Cache, key: &str) -> Option<String> {
    let cues = &p.subtitles.as_ref()?.cues;
    let mut total = 0;
    let (spans, checks) = sources(p, cache, key);
    let (mut silent, mut compared, mut doubtful) = (0, 0, 0);
    let (mut unjudged, mut thin) = (0, 0);
    for cue in cues {
        let (holes, cover) = holes(cue, &spans, &checks);
        let found = compare(cue, &spans, &checks, &holes);
        if found.words == 0 {
            continue;
        }
        total += 1;
        if cover == Cover::Silent {
            silent += 1;
        } else if found.unjudged < found.words {
            compared += 1;
            doubtful += usize::from(!found.doubts.is_empty());
            unjudged += found.unjudged;
            thin += found.thin;
        }
    }
    if silent == total {
        return None;
    }
    let mut t = format!("subtitles: {compared} of {total} cues compared with speech checks");
    if compared == 0 {
        t.push_str(": no check covers them (inspect q=transcript verify=true, one call per line)");
    } else if doubtful == 0 && unjudged == 0 {
        t.push_str(", all words confirmed");
    } else {
        if doubtful > 0 {
            t.push_str(&format!(", {doubtful} with words not confirmed"));
        }
        if unjudged > 0 {
            t.push_str(&format!(
                ", {unjudged} words not judged (unchecked or missing V1 sound, a cut, or said outside the cue)"
            ));
        }
    }
    if thin > 0 {
        t.push_str(&format!(
            ", {thin} confirmed words with THIN SUPPORT: listen or ask the owner"
        ));
    }
    let open = total - compared - silent;
    if compared > 0 && open > 0 {
        t.push_str(&format!("; {open} not covered by a check"));
    }
    if silent > 0 {
        t.push_str(&format!("; {silent} without V1 sound"));
    }
    Some(t)
}

/// `SUBTITLE_UNCONFIRMED` for cues with words that a check of the V1 sound under them does not
/// confirm, and one `SUBTITLE_UNCHECKED` for burned transcript cues nobody has checked.
pub(crate) fn lint_subtitles(p: &Project, cache: &Cache, key: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let Some(st) = &p.subtitles else {
        return out;
    };
    let (spans, checks) = sources(p, cache, key);
    let fix = match &st.source {
        SubtitleSource::File { path, .. } => format!(
            "correct {} and run subtitles(...) again",
            path.rsplit(['/', '\\']).next().unwrap_or(path)
        ),
        SubtitleSource::Transcripts { .. } => "transcript cues are corrected as a file: export(kind=\"subtitles\", out=\"fixed.srt\"), fix the text there, subtitles(\"fixed.srt\")".into(),
    };
    let mut unchecked: Vec<(usize, &Cue, Vec<Hole>)> = Vec::new();
    for (i, cue) in st.cues.iter().enumerate() {
        let (holes, cover) = holes(cue, &spans, &checks);
        let found = compare(cue, &spans, &checks, &holes);
        if cover == Cover::Open && found.unjudged > 0 {
            unchecked.push((i, cue, holes));
        }
        if found.doubts.is_empty() {
            continue;
        }
        let again = if found.edge {
            "only a word at the edge of a check can be cleared by a wider one"
        } else {
            "checking another range does not clear this"
        };
        out.push(
            Diagnostic::new(
                Severity::Warn,
                "SUBTITLE_UNCONFIRMED",
                format!("cue{}", i + 1),
                format!(
                    "not confirmed by the speech check: {}. Keep only confirmed words, never pick a variant; else ask the owner or drop the cue ({again}). To fix: {fix}",
                    found.doubts.join(", ")
                ),
            )
            .at(cue.start, cue.end),
        );
    }
    let from_transcripts = matches!(st.source, SubtitleSource::Transcripts { .. });
    if let (true, true, Some((i, cue, holes))) = (st.burn, from_transcripts, unchecked.first())
        && let Some(call) = call_for(p, cue, &spans, holes)
    {
        out.push(Diagnostic::new(
                Severity::Info,
                "SUBTITLE_UNCHECKED",
                "subtitles",
                format!(
                    "{} of {} burned cues come from one run of the speech model and have words that were never checked; check each line before delivering, cue{} with {call}",
                    unchecked.len(),
                    st.cues.len(),
                    i + 1
                ),
            ));
    }
    out
}

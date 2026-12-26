//! Speech transcripts: words with source times, produced by an optional, named speech model
//! (see `cinecut-media::transcribe`). Nothing here is inferred: a transcript records the model
//! that produced it and which source ranges were sent to it.
//!
//! Speech models place timestamps poorly across long non-speech stretches (whisper models
//! anchor the first word at 0 after a long silence). Long measured silences are therefore
//! removed before transcription (`speech_regions`), and model times on the compacted audio
//! are mapped back to source time (`map_back`).

use crate::time::Time;
use serde::{Deserialize, Serialize};

/// Bumped when the transcript format or the region rules change (part of cache keys).
/// 2: no text context between windows, likely hallucinations dropped.
pub const TRANSCRIPT_VERSION: u32 = 2;
/// Silences at least this long are not sent to the speech model.
pub const MIN_SKIPPED_SILENCE: Time = Time(705_600_000);
/// Measured silence kept around speech, so word onsets are not clipped.
pub const SPEECH_PAD: Time = Time(141_120_000);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    /// Source time `[start, end)` of the word.
    pub start: Time,
    pub end: Time,
    pub text: String,
    /// Mean token probability reported by the model, when it reports one.
    pub conf: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub version: u32,
    /// Backend, version and model file, e.g. `whisper.cpp 1.9.6 ggml-base.en.bin`.
    pub model: String,
    /// Language reported by the model.
    pub language: Option<String>,
    /// Source ranges sent to the model; time outside them is measured silence.
    pub regions: Vec<(Time, Time)>,
    pub words: Vec<Word>,
    /// Words the model produced that were dropped as likely hallucinations
    /// (`drop_hallucinations`).
    #[serde(default)]
    pub dropped: usize,
}

impl Transcript {
    /// Words overlapping `[from, to)`.
    pub fn words_in(&self, from: Time, to: Time) -> impl Iterator<Item = &Word> {
        self.words
            .iter()
            .filter(move |w| w.end > from && w.start < to)
    }
}

/// Lower-case alphanumeric tokens of a text (apostrophes kept inside words), for matching
/// what was said: `"Dog,"` -> `["dog"]`, `"well-known"` -> `["well", "known"]`.
pub fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .map(|t| t.trim_matches('\''))
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// Every occurrence of `query` as consecutive spoken words, as inclusive word index ranges.
/// Matching ignores case and punctuation; an empty query matches nothing.
pub fn find_phrase(words: &[Word], query: &str) -> Vec<(usize, usize)> {
    let q = tokens(query);
    if q.is_empty() {
        return Vec::new();
    }
    let flat: Vec<(usize, String)> = words
        .iter()
        .enumerate()
        .flat_map(|(i, w)| tokens(&w.text).into_iter().map(move |t| (i, t)))
        .collect();
    let mut hits = Vec::new();
    if flat.len() < q.len() {
        return hits;
    }
    for start in 0..=flat.len() - q.len() {
        if flat[start..start + q.len()]
            .iter()
            .zip(&q)
            .all(|((_, t), want)| t == want)
        {
            let (a, b) = (flat[start].0, flat[start + q.len() - 1].0);
            if hits.last() != Some(&(a, b)) {
                hits.push((a, b));
            }
        }
    }
    hits
}

/// The word a cut at source time `t` falls inside, at least `margin` from both of its ends
/// (word times are the model's estimate, so cuts near a boundary are not reported).
pub fn word_cut_at(words: &[Word], t: Time, margin: Time) -> Option<&Word> {
    words
        .iter()
        .find(|w| t > w.start.saturating_add(margin) && t < w.end.saturating_sub(margin))
}

/// Source ranges to transcribe within `[0, duration)`: everything except measured silences
/// of at least `min_gap`, each kept `pad` short on both sides. Ranges are sorted and disjoint.
pub fn speech_regions(
    duration: Time,
    silences: &[(Time, Time)],
    min_gap: Time,
    pad: Time,
) -> Vec<(Time, Time)> {
    let mut gaps: Vec<(Time, Time)> = silences
        .iter()
        .map(|&(a, b)| (a.max(Time::ZERO), b.min(duration)))
        .filter(|(a, b)| b.saturating_sub(*a) >= min_gap)
        .map(|(a, b)| {
            // Keep padding next to speech, but not at the ends of the file.
            let a = if a <= Time::ZERO {
                a
            } else {
                a.saturating_add(pad)
            };
            let b = if b >= duration {
                b
            } else {
                b.saturating_sub(pad)
            };
            (a, b)
        })
        .filter(|(a, b)| b > a)
        .collect();
    gaps.sort();
    let mut out = Vec::new();
    let mut cursor = Time::ZERO;
    for (a, b) in gaps {
        if a > cursor {
            out.push((cursor, a));
        }
        cursor = cursor.max(b);
    }
    if duration > cursor {
        out.push((cursor, duration));
    }
    out
}

/// Map a time on the concatenation of `regions` back to source time. Times past the end map
/// to the end of the last region.
pub fn map_back(regions: &[(Time, Time)], t: Time) -> Time {
    let mut offset = Time::ZERO;
    for &(a, b) in regions {
        let len = b.saturating_sub(a);
        if t < offset.saturating_add(len) {
            return a.saturating_add(t.saturating_sub(offset));
        }
        offset = offset.saturating_add(len);
    }
    regions.last().map(|r| r.1).unwrap_or(t)
}

/// Words longer than this are not speech: whisper stretches a hallucinated word over noise
/// (a 12 s "DimaTorzok" at confidence 1.0 was seen on wind noise).
pub const MAX_WORD: Time = Time(2 * crate::time::FLICKS + crate::time::FLICKS / 2);

/// Phrases whisper models write on silence and noise: subtitle credits from their training
/// data, matched on lower-case tokens.
const HALLUCINATED: &[&[&str]] = &[
    &["редактор", "субтитров"],
    &["субтитры", "сделал"],
    &["субтитры", "делал"],
    &["субтитры", "создавал"],
    &["субтитры", "подогнал"],
    &["корректор", "а"],
    &["dimatorzok"],
    &["продолжение", "следует"],
    &["amara", "org"],
    &["subtitles", "by"],
    &["thanks", "for", "watching"],
];

/// Drop what a speech model invents rather than hears: subtitle-credit phrases, a phrase of up
/// to four words repeated three or more times in a row (decoder loops; the first time is kept),
/// and over-long words. Returns the kept words and how many were dropped.
pub fn drop_hallucinations(words: Vec<Word>) -> (Vec<Word>, usize) {
    let n = words.len();
    let toks: Vec<Vec<String>> = words.iter().map(|w| tokens(&w.text)).collect();
    let mut drop = vec![false; n];
    for (i, w) in words.iter().enumerate() {
        if w.end.saturating_sub(w.start) > MAX_WORD {
            drop[i] = true;
        }
    }
    // Credit phrases: the phrase's tokens over consecutive words, then the rest of that
    // sentence (names and initials follow them).
    let flat: Vec<(usize, &str)> = toks
        .iter()
        .enumerate()
        .flat_map(|(i, t)| t.iter().map(move |x| (i, x.as_str())))
        .collect();
    for phrase in HALLUCINATED {
        for k in 0..flat.len() {
            if flat.len() - k >= phrase.len()
                && phrase.iter().enumerate().all(|(j, p)| flat[k + j].1 == *p)
            {
                let first = flat[k].0;
                let mut i = first;
                while i < n {
                    drop[i] = true;
                    let ends = words[i].text.trim_end().ends_with(['.', '!', '?']);
                    i += 1;
                    if ends && i > flat[k + phrase.len() - 1].0 {
                        break;
                    }
                }
            }
        }
    }
    // Loops: a run of 1..=4 words repeated at least three times in a row.
    let key = |i: usize| toks[i].join(" ");
    let mut i = 0;
    while i < n {
        let mut skipped = false;
        for len in 1..=4usize {
            let mut reps = 1;
            while i + (reps + 1) * len <= n
                && (0..len).all(|j| key(i + j) == key(i + reps * len + j) && !key(i + j).is_empty())
            {
                reps += 1;
            }
            if reps >= 3 {
                for d in drop.iter_mut().take(i + reps * len).skip(i + len) {
                    *d = true;
                }
                i += reps * len;
                skipped = true;
                break;
            }
        }
        if !skipped {
            i += 1;
        }
    }
    let dropped = drop.iter().filter(|d| **d).count();
    let kept = words
        .into_iter()
        .zip(drop)
        .filter(|(_, d)| !d)
        .map(|(w, _)| w)
        .collect();
    (kept, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Time {
        Time::parse_secs(x).unwrap()
    }

    #[test]
    fn regions_skip_long_silences_with_padding() {
        let d = s("20");
        let silences = [
            (s("0"), s("2")),     // leading: removed up to 1.8 (padding before speech)
            (s("5"), s("5.5")),   // short: kept
            (s("9"), s("12")),    // removed 9.2..11.8
            (s("18.5"), s("20")), // trailing: removed from 18.7
        ];
        let r = speech_regions(d, &silences, MIN_SKIPPED_SILENCE, SPEECH_PAD);
        assert_eq!(
            r,
            vec![(s("1.8"), s("9.2")), (s("11.8"), s("18.7"))],
            "{r:?}"
        );
        assert_eq!(
            speech_regions(d, &[], MIN_SKIPPED_SILENCE, SPEECH_PAD),
            vec![(Time::ZERO, d)]
        );
        // Entirely silent: nothing to transcribe.
        assert!(speech_regions(d, &[(s("0"), d)], MIN_SKIPPED_SILENCE, SPEECH_PAD).is_empty());
    }

    #[test]
    fn times_map_back_through_regions() {
        let r = vec![(s("1.8"), s("9.2")), (s("11.8"), s("18.7"))];
        assert_eq!(map_back(&r, s("0")), s("1.8"));
        assert_eq!(map_back(&r, s("0.21")), s("2.01"));
        assert_eq!(
            map_back(&r, s("7.4")),
            s("11.8"),
            "start of the second region"
        );
        assert_eq!(map_back(&r, s("8")), s("12.4"));
        assert_eq!(map_back(&r, s("99")), s("18.7"));
        assert_eq!(map_back(&[], s("3")), s("3"));
    }

    fn word(a: &str, b: &str, t: &str) -> Word {
        Word {
            start: s(a),
            end: s(b),
            text: t.into(),
            conf: None,
        }
    }

    #[test]
    fn phrases_match_spoken_words() {
        assert_eq!(
            tokens("Well-known, \"dog's\" DOG."),
            vec!["well", "known", "dog's", "dog"]
        );
        let words = vec![
            word("0", "0.3", "The"),
            word("0.3", "0.6", "lazy"),
            word("0.6", "0.9", "dog,"),
            word("1", "1.2", "a"),
            word("1.2", "1.5", "LAZY"),
            word("1.5", "1.8", "dog."),
            word("2", "2.4", "well-known"),
        ];
        assert_eq!(find_phrase(&words, "lazy dog"), vec![(1, 2), (4, 5)]);
        assert_eq!(find_phrase(&words, "Dog, a lazy"), vec![(2, 4)]);
        assert_eq!(find_phrase(&words, "known"), vec![(6, 6)]);
        assert_eq!(find_phrase(&words, "well known"), vec![(6, 6)]);
        assert!(find_phrase(&words, "cat").is_empty());
        assert!(find_phrase(&words, " ,. ").is_empty());
        assert!(find_phrase(&[], "dog").is_empty());
    }

    #[test]
    fn cuts_inside_words() {
        let words = vec![word("1", "1.5", "hello"), word("1.5", "2", "world")];
        let m = Time::from_millis(50);
        assert_eq!(word_cut_at(&words, s("1.2"), m).unwrap().text, "hello");
        assert!(word_cut_at(&words, s("1.5"), m).is_none(), "between words");
        assert!(
            word_cut_at(&words, s("1.53"), m).is_none(),
            "within the margin"
        );
        assert!(word_cut_at(&words, s("0.5"), m).is_none());
    }

    #[test]
    fn words_in_a_range() {
        let w = |a: &str, b: &str, t: &str| Word {
            start: s(a),
            end: s(b),
            text: t.into(),
            conf: None,
        };
        let t = Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: "m".into(),
            language: None,
            regions: vec![],
            words: vec![w("1", "1.5", "a"), w("1.5", "2", "b"), w("3", "4", "c")],
        };
        let got: Vec<&str> = t
            .words_in(s("1.6"), s("3.5"))
            .map(|w| w.text.as_str())
            .collect();
        assert_eq!(got, vec!["b", "c"]);
    }

    #[test]
    fn hallucinated_words_are_dropped() {
        let w = |a: i64, b: i64, t: &str| Word {
            start: Time::from_millis(a),
            end: Time::from_millis(b),
            text: t.into(),
            conf: Some(0.9),
        };
        let words = vec![
            w(0, 400, "Это"),
            w(400, 900, "Казахстан?"),
            w(1000, 13000, "DimaTorzok"),
            w(14000, 14300, "Редактор"),
            w(14300, 14800, "субтитров"),
            w(14800, 15000, "А.Семкин."),
            w(16000, 16300, "Ага,"),
            w(16300, 16700, "уезжай."),
            w(17000, 17300, "Ага,"),
            w(17300, 17700, "уезжай."),
            w(18000, 18300, "Ага,"),
            w(18300, 18700, "уезжай."),
            w(19000, 19400, "Красиво."),
        ];
        let (kept, dropped) = drop_hallucinations(words);
        let texts: Vec<&str> = kept.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["Это", "Казахстан?", "Ага,", "уезжай.", "Красиво."]
        );
        assert_eq!(dropped, 8);
        // Ordinary speech, including a word said twice, stays.
        let (kept, dropped) = drop_hallucinations(vec![
            w(0, 300, "Да,"),
            w(300, 600, "да,"),
            w(700, 1200, "редактор"),
            w(1200, 1700, "сказал."),
        ]);
        assert_eq!((kept.len(), dropped), (4, 0));
    }
}

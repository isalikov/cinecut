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
pub const TRANSCRIPT_VERSION: u32 = 1;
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
}

impl Transcript {
    /// Words overlapping `[from, to)`.
    pub fn words_in(&self, from: Time, to: Time) -> impl Iterator<Item = &Word> {
        self.words
            .iter()
            .filter(move |w| w.end > from && w.start < to)
    }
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

    #[test]
    fn words_in_a_range() {
        let w = |a: &str, b: &str, t: &str| Word {
            start: s(a),
            end: s(b),
            text: t.into(),
            conf: None,
        };
        let t = Transcript {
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
}

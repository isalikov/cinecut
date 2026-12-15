//! Speech transcripts in the engine: the optional backend, the per-source cache and
//! `inspect q=transcript`. A transcript belongs to a source file (keyed by its content
//! fingerprint and the model), like analysis; it is never part of the project.

use crate::{Engine, InspectReq, Reply, page, watch};
use cinecut_core::time::Time;
use cinecut_core::transcript::{MIN_SKIPPED_SILENCE, SPEECH_PAD, Transcript, Word, speech_regions};
use cinecut_media::{CancelToken, Transcriber};
use serde_json::json;
use std::path::Path;

/// A transcript line ends at a pause this long, after sentence punctuation, or at this many
/// words.
const LINE_PAUSE: Time = Time(352_800_000);
const LINE_WORDS: usize = 14;

/// Group words into readable lines: `00:02.010-00:04.800 The quick brown fox …`.
pub fn transcript_lines(words: &[&Word]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur: Vec<&Word> = Vec::new();
    let flush = |cur: &mut Vec<&Word>, lines: &mut Vec<String>| {
        if let (Some(first), Some(last)) = (cur.first(), cur.last()) {
            let text: Vec<&str> = cur.iter().map(|w| w.text.as_str()).collect();
            lines.push(format!(
                "{}-{} {}",
                first.start.clock_short(),
                last.end.clock_short(),
                text.join(" ")
            ));
        }
        cur.clear();
    };
    for w in words {
        if let Some(prev) = cur.last() {
            if w.start.saturating_sub(prev.end) >= LINE_PAUSE {
                flush(&mut cur, &mut lines);
            }
        }
        cur.push(w);
        let sentence_end = w.text.ends_with(['.', '?', '!']);
        if sentence_end || cur.len() >= LINE_WORDS {
            flush(&mut cur, &mut lines);
        }
    }
    flush(&mut cur, &mut lines);
    lines
}

impl Engine {
    /// Replace the speech backend (`None` disables transcription). The default comes from the
    /// environment (`CINECUT_WHISPER_MODEL`, see `WhisperCpp::from_env`).
    pub fn set_transcriber(&mut self, t: Option<Box<dyn Transcriber>>) {
        if t.is_none() {
            self.transcriber_err = "disabled".into();
        }
        self.transcriber = t;
    }

    /// Transcript of an asset's audio, cached per source content and model; transcribed on
    /// first use. Long measured silences (the audio analysis) are not sent to the model.
    /// Returns the transcript and, when it was computed now, the time it took.
    pub fn transcript(
        &mut self,
        id: &str,
        cancel: &CancelToken,
    ) -> Result<(Transcript, Option<u128>), String> {
        let a = self
            .project()
            .assets
            .get(id)
            .cloned()
            .ok_or_else(|| format!("no asset '{id}'"))?;
        if a.media.audio.is_none() {
            return Err(format!("asset '{id}' has no audio stream"));
        }
        let key = match &self.transcriber {
            Some(t) => t.key().to_string(),
            None => {
                return Err(format!(
                    "transcription unavailable: {}",
                    self.transcriber_err
                ));
            }
        };
        if let Some(t) = self.cache.transcript(&a.fingerprint, &key) {
            return Ok((t, None));
        }
        let t0 = std::time::Instant::now();
        let (audio, _) = self.audio_analysis(&a, cancel)?;
        let regions = speech_regions(
            a.audio_duration(),
            &audio.silence,
            MIN_SKIPPED_SILENCE,
            SPEECH_PAD,
        );
        let transcriber = self
            .transcriber
            .as_ref()
            .ok_or("transcription unavailable")?;
        let t = transcriber
            .transcribe(Path::new(&a.path), &regions, cancel)
            .map_err(|e| format!("transcription failed: {e}"))?;
        self.cache.put_transcript(&a.fingerprint, &key, &t)?;
        Ok((t, Some(t0.elapsed().as_millis())))
    }

    pub(crate) fn inspect_transcript(&mut self, req: &InspectReq, cancel: &CancelToken) -> Reply {
        let Some(id) = req.id.clone() else {
            return Reply::err("ERR q=transcript needs id=<asset id>");
        };
        let fps = self.project().settings.fps;
        let time = |v: &Option<serde_json::Value>| v.as_ref().map(|v| watch::time_arg(v, fps));
        let (from, to) = match (time(&req.from).transpose(), time(&req.to).transpose()) {
            (Ok(f), Ok(t)) => (f.unwrap_or(Time::ZERO), t.unwrap_or(Time(i64::MAX))),
            (Err(e), _) | (_, Err(e)) => return Reply::err(format!("ERR {e}")),
        };
        let (t, computed) = match self.transcript(&id, cancel) {
            Ok(x) => x,
            Err(e) => return Reply::err(format!("ERR {e}")),
        };
        let words: Vec<&Word> = t.words_in(from, to).collect();
        let lines = transcript_lines(&words);
        let limit = req.limit.unwrap_or(50).clamp(1, 500);
        let offset = req.offset.unwrap_or(0);
        let shown: Vec<String> = lines.iter().skip(offset).take(limit).cloned().collect();
        let mut text = format!(
            "transcript of {id}{}: {} words by {} ({})",
            t.language
                .as_deref()
                .map(|l| format!(" ({l})"))
                .unwrap_or_default(),
            words.len(),
            t.model,
            match computed {
                Some(ms) => format!("transcribed in {ms} ms"),
                None => "cached".into(),
            }
        );
        text.push('\n');
        text.push_str(&page("lines", lines.len(), offset, shown));
        // Time not sent to the model: measured silence of at least 1 s.
        let mut skipped = Vec::new();
        let mut cursor = Time::ZERO;
        for &(a, b) in &t.regions {
            if a > cursor {
                skipped.push(format!("{}-{}", cursor.clock_short(), a.clock_short()));
            }
            cursor = b;
        }
        if !skipped.is_empty() {
            text.push_str(&format!(
                "\nnot transcribed (measured silence): {}",
                skipped.join(" ")
            ));
        }
        let data = json!({
            "asset": id,
            "model": t.model,
            "language": t.language,
            "words": words.iter().map(|w| json!({
                "start": w.start.as_secs_f64(),
                "end": w.end.as_secs_f64(),
                "text": w.text,
                "conf": w.conf,
            })).collect::<Vec<_>>(),
        });
        Reply::ok(text).with_data(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_break_at_pauses_sentences_and_length() {
        let s = |x: &str| Time::parse_secs(x).unwrap();
        let w = |a: &str, b: &str, t: &str| Word {
            start: s(a),
            end: s(b),
            text: t.into(),
            conf: None,
        };
        let words = [
            w("1", "1.2", "Hello"),
            w("1.2", "1.5", "there."),
            w("1.6", "1.9", "Next"),
            w("1.9", "2.1", "line"),
            w("3", "3.3", "after"),
            w("3.3", "3.6", "pause"),
        ];
        let refs: Vec<&Word> = words.iter().collect();
        assert_eq!(
            transcript_lines(&refs),
            vec![
                "00:01.000-00:01.500 Hello there.",
                "00:01.600-00:02.100 Next line",
                "00:03.000-00:03.600 after pause"
            ]
        );
    }
}

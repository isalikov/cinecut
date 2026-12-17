//! Optional speech transcription.
//!
//! A `Transcriber` turns source ranges of a media file into words with source times. The
//! first backend runs the whisper.cpp CLI (`whisper-cli`) as a subprocess: FFmpeg cuts the
//! requested ranges (the caller passes speech regions, with long measured silences removed)
//! and joins them into a 16 kHz mono WAV in a temporary directory; whisper.cpp writes one
//! segment per word (`-ml 1 -sow`) with token probabilities (`-ojf`); times on the joined
//! audio are mapped back to source time. There is no fallback: without a configured model
//! there is no transcript.

use crate::backend::{Backend, find_tool};
use crate::error::MediaError;
use crate::probe;
use crate::process::{self, CancelToken, Limits};
use crate::tmp::TempDir;
use cinecut_core::project::fnv1a64;
use cinecut_core::time::Time;
use cinecut_core::transcript::{TRANSCRIPT_VERSION, Transcript, Word, map_back};
use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A speech-to-text backend.
pub trait Transcriber: Send + Sync {
    /// Backend, version and model file, recorded in every transcript.
    fn model(&self) -> &str;
    /// Cache identity: changes with the backend, the model file, the language setting and
    /// the transcript format.
    fn key(&self) -> &str;
    /// One line for `doctor`.
    fn describe(&self) -> String;
    /// Transcribe `regions` (sorted, disjoint source ranges) of the first audio stream of
    /// `path`. Word times are source times.
    fn transcribe(
        &self,
        path: &Path,
        regions: &[(Time, Time)],
        cancel: &CancelToken,
    ) -> Result<Transcript, MediaError>;
}

/// whisper.cpp through its `whisper-cli` program.
#[derive(Debug, Clone)]
pub struct WhisperCpp {
    binary: PathBuf,
    model_path: PathBuf,
    ffmpeg: PathBuf,
    language: String,
    threads: usize,
    model: String,
    key: String,
    /// Silero VAD model for whisper.cpp's `--vad`: `CINECUT_WHISPER_VAD_MODEL`, or a
    /// `ggml-silero*.bin` next to the speech model.
    vad: Option<PathBuf>,
}

impl WhisperCpp {
    /// Configure from the environment: `CINECUT_WHISPER_MODEL` (a ggml model file, required),
    /// `CINECUT_WHISPER` or `whisper-cli` on `PATH`, `CINECUT_WHISPER_LANG` (default `auto`).
    pub fn from_env(ffmpeg: &Path) -> Result<WhisperCpp, String> {
        let model = crate::config::var_os("CINECUT_WHISPER_MODEL").ok_or(
            "not configured: install whisper.cpp (whisper-cli) and set CINECUT_WHISPER_MODEL to a ggml model file, e.g. ggml-base.en.bin",
        )?;
        let binary = find_tool("whisper-cli", "CINECUT_WHISPER")
            .ok_or("whisper-cli not found on PATH (install whisper.cpp or set CINECUT_WHISPER)")?;
        let language = crate::config::var("CINECUT_WHISPER_LANG").unwrap_or_else(|| "auto".into());
        WhisperCpp::new(
            binary,
            PathBuf::from(model),
            ffmpeg.to_path_buf(),
            &language,
        )
    }

    pub fn new(
        binary: PathBuf,
        model_path: PathBuf,
        ffmpeg: PathBuf,
        language: &str,
    ) -> Result<WhisperCpp, String> {
        if !model_path.is_file() {
            return Err(format!(
                "whisper model '{}' does not exist",
                model_path.display()
            ));
        }
        let (out, fin) = process::run(
            &binary,
            &[OsString::from("--version")],
            Limits::secs(20),
            &CancelToken::new(),
        )
        .map_err(|e| format!("cannot run {}: {e}", binary.display()))?;
        // whisper-cli prints its version on stdout or stderr depending on the build.
        let text = format!("{}\n{}", String::from_utf8_lossy(&out), fin.stderr_tail);
        let version = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("whisper.cpp version:"))
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|| "(unknown version)".into());
        let file = model_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let model = format!("whisper.cpp {version} {file}");
        let fp = probe::fingerprint(&model_path).map_err(|e| e.to_string())?;
        let language = if language.trim().is_empty() {
            "auto".to_string()
        } else {
            language.trim().to_string()
        };
        let vad = crate::config::var_os("CINECUT_WHISPER_VAD_MODEL")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(|| {
                let dir = model_path.parent()?;
                let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
                    .ok()?
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("ggml-silero") && n.ends_with(".bin"))
                    })
                    .collect();
                found.sort();
                found.pop()
            });
        let vad_name = vad
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let model = match &vad_name {
            Some(v) => format!("{model} +vad {v}"),
            None => model,
        };
        let key = format!(
            "{:016x}",
            fnv1a64(format!("{model}|{fp}|{language}|t{TRANSCRIPT_VERSION}").as_bytes())
        );
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        Ok(WhisperCpp {
            binary,
            model_path,
            ffmpeg,
            language,
            threads,
            model,
            key,
            vad,
        })
    }
}

/// FFmpeg arguments that join `regions` of the first audio stream into a 16 kHz mono WAV.
pub fn extract_args(input: &Path, regions: &[(Time, Time)], wav: &Path) -> Vec<OsString> {
    let mut graph: Vec<String> = Vec::new();
    let mut ins = String::new();
    for (i, (a, b)) in regions.iter().enumerate() {
        graph.push(format!(
            "[0:a:0]atrim=start={}:end={},asetpts=PTS-STARTPTS[s{i}]",
            a.decimal_secs(),
            b.decimal_secs()
        ));
        ins.push_str(&format!("[s{i}]"));
    }
    graph.push(format!(
        "{ins}concat=n={}:v=0:a=1,aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono[speech]",
        regions.len()
    ));
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-protocol_whitelist",
        "file",
        "-i",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(Backend::input(input));
    args.push("-filter_complex".into());
    args.push(graph.join(";").into());
    args.extend(
        ["-map", "[speech]", "-c:a", "pcm_s16le"]
            .iter()
            .map(OsString::from),
    );
    args.push(wav.as_os_str().to_os_string());
    args
}

/// A word as whisper.cpp reports it, in milliseconds of its input audio.
#[derive(Debug, Clone, PartialEq)]
pub struct RawWord {
    pub from_ms: i64,
    pub to_ms: i64,
    pub text: String,
    pub conf: Option<f32>,
}

/// Words of a whisper.cpp `-ojf` JSON file and the language it reports. Special tokens
/// (`[_BEG_]`, `[_TT_…]`) do not count towards the confidence; a segment of punctuation only
/// is attached to the previous word.
pub fn parse_whisper_json(text: &str) -> Result<(Vec<RawWord>, Option<String>), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("invalid whisper JSON: {e}"))?;
    let language = v["result"]["language"].as_str().map(String::from);
    let segments = v["transcription"]
        .as_array()
        .ok_or("whisper JSON has no transcription array")?;
    let mut words: Vec<RawWord> = Vec::new();
    for seg in segments {
        let text = seg["text"].as_str().unwrap_or("").trim();
        if text.is_empty() {
            continue;
        }
        let from = seg["offsets"]["from"].as_i64().unwrap_or(0);
        let to = seg["offsets"]["to"].as_i64().unwrap_or(from).max(from);
        let probs: Vec<f64> = seg["tokens"]
            .as_array()
            .map(|t| {
                t.iter()
                    .filter(|tok| {
                        !tok["text"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("[_") && s.ends_with(']'))
                    })
                    .filter_map(|tok| tok["p"].as_f64())
                    .collect()
            })
            .unwrap_or_default();
        let conf =
            (!probs.is_empty()).then(|| (probs.iter().sum::<f64>() / probs.len() as f64) as f32);
        match words.last_mut() {
            Some(prev) if !text.chars().any(char::is_alphanumeric) => {
                prev.text.push_str(text);
                prev.to_ms = prev.to_ms.max(to);
            }
            _ => words.push(RawWord {
                from_ms: from,
                to_ms: to,
                text: text.to_string(),
                conf,
            }),
        }
    }
    Ok((words, language))
}

impl Transcriber for WhisperCpp {
    fn model(&self) -> &str {
        &self.model
    }

    fn key(&self) -> &str {
        &self.key
    }

    fn describe(&self) -> String {
        let mb = std::fs::metadata(&self.model_path)
            .map(|m| m.len() as f64 / 1e6)
            .unwrap_or(0.0);
        format!(
            "{} at {} (model {}, {mb:.1} MB, language {})",
            self.model,
            self.binary.display(),
            self.model_path.display(),
            self.language
        )
    }

    fn transcribe(
        &self,
        path: &Path,
        regions: &[(Time, Time)],
        cancel: &CancelToken,
    ) -> Result<Transcript, MediaError> {
        let mut transcript = Transcript {
            dropped: 0,
            version: TRANSCRIPT_VERSION,
            model: self.model.clone(),
            language: None,
            regions: regions.to_vec(),
            words: Vec::new(),
        };
        if regions.is_empty() {
            return Ok(transcript);
        }
        let speech: f64 = regions
            .iter()
            .map(|(a, b)| b.saturating_sub(*a).as_secs_f64())
            .sum();
        let dir = TempDir::new("whisper")?;
        let wav = dir.path().join("speech.wav");
        let (_, fin) = process::run(
            &self.ffmpeg,
            &extract_args(path, regions, &wav),
            Limits {
                timeout: Duration::from_secs(120 + (speech * 2.0) as u64),
                max_stdout: 1 << 20,
            },
            cancel,
        )?;
        process::check(&fin, "speech audio extraction")?;
        let prefix = dir.path().join("words");
        let mut args: Vec<OsString> = vec!["-m".into(), self.model_path.clone().into()];
        args.push("-f".into());
        args.push(wav.clone().into());
        // `-mc 0`: no text context carried between 30 s windows, which is what lets a
        // hallucinated line repeat for minutes over noise; `-sns`: no non-speech tokens.
        for a in [
            "-l",
            &self.language,
            "-ml",
            "1",
            "-sow",
            "-ojf",
            "-np",
            "-mc",
            "0",
            "-sns",
            "-t",
        ] {
            args.push(a.into());
        }
        args.push(self.threads.to_string().into());
        if let Some(v) = &self.vad {
            args.push("--vad".into());
            args.push("-vm".into());
            args.push(v.clone().into());
        }
        args.push("-of".into());
        args.push(prefix.clone().into());
        let (_, fin) = process::run(
            &self.binary,
            &args,
            Limits {
                timeout: Duration::from_secs(300 + (speech * 10.0) as u64),
                max_stdout: 64 << 20,
            },
            cancel,
        )?;
        process::check(&fin, "whisper.cpp transcription")?;
        let json_path = prefix.with_extension("json");
        let bytes = std::fs::read(&json_path).map_err(|e| {
            MediaError::Io(format!(
                "whisper.cpp wrote no '{}': {e}",
                json_path.display()
            ))
        })?;
        let (words, language) =
            parse_whisper_json(&String::from_utf8_lossy(&bytes)).map_err(MediaError::Io)?;
        transcript.language = language;
        let words: Vec<Word> = words
            .into_iter()
            .map(|w| {
                let start = map_back(regions, Time::from_millis(w.from_ms));
                let end = map_back(regions, Time::from_millis(w.to_ms)).max(start);
                Word {
                    start,
                    end,
                    text: w.text,
                    conf: w.conf,
                }
            })
            .collect();
        (transcript.words, transcript.dropped) =
            cinecut_core::transcript::drop_hallucinations(words);
        Ok(transcript)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Output of whisper.cpp 1.9.6 (`ggml-tiny.en.bin`, `-ml 1 -sow -ojf`) for synthetic
    /// speech, trimmed to the fields Cinecut reads plus a few it ignores.
    const REAL: &str = r#"{"systeminfo":"WHISPER : CPU","model":{"type":"tiny","multilingual":false},
"params":{"model":"ggml-tiny.en.bin","language":"en","translate":false},"result":{"language":"en"},
"transcription":[
{"timestamps":{"from":"00:00:00,000","to":"00:00:00,160"},"offsets":{"from":0,"to":160},"text":"","tokens":[{"text":"[_BEG_]","offsets":{"from":0,"to":0},"id":50363,"p":0.978762,"t_dtw":-1}]},
{"timestamps":{"from":"00:00:00,160","to":"00:00:00,220"},"offsets":{"from":160,"to":220},"text":" The","tokens":[{"text":" The","offsets":{"from":160,"to":220},"id":383,"p":0.874886,"t_dtw":-1}]},
{"timestamps":{"from":"00:00:00,220","to":"00:00:00,590"},"offsets":{"from":220,"to":590},"text":" quick","tokens":[{"text":" quick","id":2068,"p":0.662109,"t_dtw":-1}]},
{"offsets":{"from":2370,"to":2950},"text":" dog,","tokens":[{"text":" dog","p":0.98},{"text":",","p":0.92}]},
{"offsets":{"from":2950,"to":3000},"text":".","tokens":[{"text":".","p":0.5}]},
{"offsets":{"from":3740,"to":4240},"text":" video.","tokens":[{"text":" video","p":0.97},{"text":".","p":0.59},{"text":"[_TT_300]","p":0.19}]}
]}"#;

    #[test]
    fn parses_real_whisper_output() {
        let (words, lang) = parse_whisper_json(REAL).unwrap();
        assert_eq!(lang.as_deref(), Some("en"));
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["The", "quick", "dog,.", "video."]);
        assert_eq!((words[0].from_ms, words[0].to_ms), (160, 220));
        assert_eq!(
            words[2].to_ms, 3000,
            "punctuation extends the previous word"
        );
        let conf = |i: usize| words[i].conf.unwrap();
        assert!((conf(0) - 0.874886).abs() < 1e-6);
        assert!((conf(2) - 0.95).abs() < 1e-6, "mean of the word's tokens");
        assert!((conf(3) - 0.78).abs() < 1e-6, "special tokens do not count");
        assert!(parse_whisper_json("{}").is_err());
        assert!(parse_whisper_json("not json").is_err());
    }

    #[test]
    fn extraction_joins_regions_at_16k_mono() {
        let s = |x: &str| Time::parse_secs(x).unwrap();
        let args = extract_args(
            Path::new("/m/a.mp4"),
            &[(s("1.8"), s("9.2")), (s("11.8"), s("18.7"))],
            Path::new("/tmp/x/speech.wav"),
        );
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(joined.contains(&"file:/m/a.mp4".to_string()));
        let g = &joined[joined.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(g.starts_with("[0:a:0]atrim=start=1.800000000:end=9.200000000,asetpts=PTS-STARTPTS[s0];[0:a:0]atrim=start=11.800000000:end=18.700000000"), "{g}");
        assert!(g.ends_with("[s0][s1]concat=n=2:v=0:a=1,aresample=16000,aformat=sample_fmts=s16:channel_layouts=mono[speech]"), "{g}");
        assert_eq!(joined.last().unwrap(), "/tmp/x/speech.wav");
    }
}

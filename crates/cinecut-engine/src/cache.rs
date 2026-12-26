//! Persistent, content-addressed media intelligence cache.
//!
//! ```text
//! <cache>/v1/probe/<hash(path)>.json        path, size, mtime -> fingerprint + MediaInfo
//! <cache>/v1/media/<fingerprint>/video-a<N>-ff<M>.json   structural video analysis
//! <cache>/v1/media/<fingerprint>/audio-a<N>-ff<M>.json   audio analysis
//! <cache>/v1/media/<fingerprint>/transcript-<model key>.json   speech transcript
//! <cache>/v1/media/<fingerprint>/hearing-v<N>-<model key>-<from>-<to>.json   checked speech of a range (flicks)
//! <cache>/v1/media/<fingerprint>/frames/<t>_<w>x<h>_<look>.ppm  extracted frames
//! <cache>/v1/previews/<content_id>.mp4                   timeline previews by project state
//! <cache>/v1/loudness/<kind>-<key>-a<N>-ff<M>.json        mix loudness (before the master
//!                                                        stage) / loudness of a full render
//! ```
//! Analysis keys include the source fingerprint, the analysis algorithm version and the FFmpeg
//! major version, so a changed file, algorithm or decoder never reuses stale results.

use crate::fs::write_atomic;
use cinecut_model::hearing::{HEARING_VERSION, Hearing};
use cinecut_model::project::{MediaInfo, fnv1a64};
use cinecut_model::time::Time;
use cinecut_model::transcript::{TRANSCRIPT_VERSION, Transcript};
use cinecut_perception::audio::{AUDIO_ANALYSIS_VERSION, AudioAnalysis};
use cinecut_perception::image::Image;
use cinecut_perception::video::{ANALYSIS_VERSION, VideoAnalysis};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Integrated loudness (`None` when silent or too short) and sample peak of a sound mix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Loudness {
    pub lufs: Option<f32>,
    pub peak_db: f32,
}

/// An annotation in the library: written by `project` under its id there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibraryNote {
    pub project: String,
    pub id: String,
    pub start: Time,
    pub end: Time,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub confidence: Option<f64>,
    pub method: String,
    pub model: Option<String>,
    #[serde(default)]
    pub evidence: Vec<Time>,
}

#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
    backend_tag: String,
}

/// Version of the cached probe results; entries of another version are probed again
/// (2: the display size accounts for the sample aspect ratio).
const PROBE_VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct ProbeEntry {
    #[serde(default)]
    version: u32,
    path: String,
    size: u64,
    mtime_ns: u128,
    fingerprint: String,
    media: MediaInfo,
}

fn stat(path: &Path) -> Option<(u64, u128)> {
    let m = std::fs::metadata(path).ok()?;
    let mt = m
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((m.len(), mt))
}

impl Cache {
    /// `backend_version` is the FFmpeg version string; only its major number keys analyses.
    pub fn new(root: PathBuf, backend_version: &str) -> Cache {
        let major = backend_version
            .split(['.', '-'])
            .next()
            .unwrap_or("0")
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect::<String>();
        Cache {
            root: root.join("v1"),
            backend_tag: format!("ff{}", if major.is_empty() { "0" } else { &major }),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn ensure(dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create cache dir '{}': {e}", dir.display()))
    }

    fn probe_path(&self, path: &Path) -> PathBuf {
        self.root.join("probe").join(format!(
            "{:016x}.json",
            fnv1a64(path.to_string_lossy().as_bytes())
        ))
    }

    /// The cached entry when the file's size and mtime are unchanged (any version).
    fn probe_entry(&self, path: &Path) -> Option<ProbeEntry> {
        let (size, mt) = stat(path)?;
        let text = std::fs::read_to_string(self.probe_path(path)).ok()?;
        let e: ProbeEntry = serde_json::from_str(&text).ok()?;
        (e.path == path.to_string_lossy() && e.size == size && e.mtime_ns == mt).then_some(e)
    }

    /// Cached fingerprint + metadata when the file's size and mtime are unchanged and the
    /// entry is of the current version.
    pub fn probe_get(&self, path: &Path) -> Option<(String, MediaInfo)> {
        self.probe_entry(path)
            .filter(|e| e.version == PROBE_VERSION)
            .map(|e| (e.fingerprint, e.media))
    }

    pub fn probe_put(&self, path: &Path, fingerprint: &str, media: &MediaInfo) {
        let Some((size, mtime_ns)) = stat(path) else {
            return;
        };
        let p = self.probe_path(path);
        if let Some(dir) = p.parent()
            && Self::ensure(dir).is_err()
        {
            return;
        }
        let e = ProbeEntry {
            version: PROBE_VERSION,
            path: path.to_string_lossy().into_owned(),
            size,
            mtime_ns,
            fingerprint: fingerprint.to_string(),
            media: media.clone(),
        };
        if let Ok(json) = serde_json::to_vec(&e) {
            let _ = write_atomic(&p, &json);
        }
    }

    /// True when the file still matches its fingerprint (cheap stat check first).
    pub fn unchanged(&self, path: &Path, fingerprint: &str) -> Option<bool> {
        stat(path)?;
        if let Some(e) = self.probe_entry(path) {
            return Some(e.fingerprint == fingerprint);
        }
        cinecut_media::probe::fingerprint(path)
            .ok()
            .map(|fp| fp == fingerprint)
    }

    /// The directory of one source's cached results.
    pub fn media_path(&self, fingerprint: &str) -> PathBuf {
        self.media_dir(fingerprint)
    }

    fn media_dir(&self, fingerprint: &str) -> PathBuf {
        let safe: String = fingerprint
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        self.root.join("media").join(safe)
    }

    fn read_json<T: for<'de> Deserialize<'de>>(p: &Path) -> Option<T> {
        serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
    }

    fn write_json<T: Serialize>(p: &Path, v: &T) -> Result<(), String> {
        if let Some(dir) = p.parent() {
            Self::ensure(dir)?;
        }
        write_atomic(p, &serde_json::to_vec(v).map_err(|e| e.to_string())?)
    }

    fn video_path(&self, fp: &str) -> PathBuf {
        self.media_dir(fp).join(format!(
            "video-a{ANALYSIS_VERSION}-{}.json",
            self.backend_tag
        ))
    }

    fn audio_path(&self, fp: &str) -> PathBuf {
        self.media_dir(fp).join(format!(
            "audio-a{AUDIO_ANALYSIS_VERSION}-{}.json",
            self.backend_tag
        ))
    }

    pub fn video(&self, fp: &str) -> Option<VideoAnalysis> {
        Self::read_json(&self.video_path(fp))
    }

    pub fn put_video(&self, fp: &str, a: &VideoAnalysis) -> Result<(), String> {
        Self::write_json(&self.video_path(fp), a)
    }

    pub fn audio(&self, fp: &str) -> Option<AudioAnalysis> {
        Self::read_json(&self.audio_path(fp))
    }

    pub fn put_audio(&self, fp: &str, a: &AudioAnalysis) -> Result<(), String> {
        Self::write_json(&self.audio_path(fp), a)
    }

    /// Annotations of a source from every project that annotated it (the cross-project
    /// library), keyed by its fingerprint.
    pub fn notes(&self, fp: &str) -> Vec<LibraryNote> {
        Self::read_json(&self.media_dir(fp).join("notes.json")).unwrap_or_default()
    }

    pub fn put_notes(&self, fp: &str, notes: &[LibraryNote]) -> Result<(), String> {
        Self::write_json(&self.media_dir(fp).join("notes.json"), &notes)
    }

    fn transcript_path(&self, fp: &str, model_key: &str) -> PathBuf {
        let safe: String = model_key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        self.media_dir(fp).join(format!("transcript-{safe}.json"))
    }

    /// Transcript of a source by the model with this cache key (`Transcriber::key`).
    pub fn transcript(&self, fp: &str, model_key: &str) -> Option<Transcript> {
        Self::read_json::<Transcript>(&self.transcript_path(fp, model_key))
            .filter(|t| t.version == TRANSCRIPT_VERSION)
    }

    pub fn put_transcript(&self, fp: &str, model_key: &str, t: &Transcript) -> Result<(), String> {
        Self::write_json(&self.transcript_path(fp, model_key), t)
    }

    /// Start of the file names of all checks of a source by one model.
    fn hearing_prefix(model_key: &str) -> String {
        let safe: String = model_key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        format!("hearing-v{HEARING_VERSION}-{safe}-")
    }

    fn hearing_path(&self, fp: &str, model_key: &str, from: Time, to: Time) -> PathBuf {
        let prefix = Self::hearing_prefix(model_key);
        self.media_dir(fp)
            .join(format!("{prefix}{}-{}.json", from.0, to.0))
    }

    /// Checked speech of exactly this source range by the model with this cache key.
    pub fn hearing(&self, fp: &str, model_key: &str, from: Time, to: Time) -> Option<Hearing> {
        Self::read_json::<Hearing>(&self.hearing_path(fp, model_key, from, to))
            .filter(|h| h.version == HEARING_VERSION)
    }

    /// Every checked range of a source by this model, by start time.
    pub fn hearings(&self, fp: &str, model_key: &str) -> Vec<Hearing> {
        let prefix = Self::hearing_prefix(model_key);
        let Ok(dir) = std::fs::read_dir(self.media_dir(fp)) else {
            return Vec::new();
        };
        let mut all: Vec<Hearing> = dir
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                name.starts_with(&prefix) && name.ends_with(".json")
            })
            .filter_map(|e| Self::read_json::<Hearing>(&e.path()))
            .filter(|h| h.version == HEARING_VERSION)
            .collect();
        all.sort_by_key(|h| (h.from, h.to));
        all
    }

    pub fn put_hearing(&self, fp: &str, model_key: &str, h: &Hearing) -> Result<(), String> {
        Self::write_json(&self.hearing_path(fp, model_key, h.from, h.to), h)
    }

    fn loudness_path(&self, kind: &str, key: &str) -> PathBuf {
        let safe: String = key.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        self.root.join("loudness").join(format!(
            "{kind}-{safe}-a{AUDIO_ANALYSIS_VERSION}-{}.json",
            self.backend_tag
        ))
    }

    /// `kind` is `mix` (keyed by the content id without the loudness target) or `render`
    /// (a full render of a project state, keyed by its content id).
    pub fn loudness(&self, kind: &str, key: &str) -> Option<Loudness> {
        Self::read_json(&self.loudness_path(kind, key))
    }

    pub fn put_loudness(&self, kind: &str, key: &str, l: &Loudness) -> Result<(), String> {
        Self::write_json(&self.loudness_path(kind, key), l)
    }

    /// `look` keys the RGB conversion (`decode::Look::key`).
    fn frame_path(&self, fp: &str, t: Time, w: u32, h: u32, look: u64) -> PathBuf {
        self.media_dir(fp)
            .join("frames")
            .join(format!("{}_{w}x{h}_{look:016x}.ppm", t.0))
    }

    pub fn frame(&self, fp: &str, t: Time, w: u32, h: u32, look: u64) -> Option<Image> {
        let bytes = std::fs::read(self.frame_path(fp, t, w, h, look)).ok()?;
        let header = format!("P6\n{w} {h}\n255\n");
        let body = bytes.strip_prefix(header.as_bytes())?;
        Image::from_rgb(w, h, body.to_vec())
    }

    pub fn put_frame(&self, fp: &str, t: Time, look: u64, img: &Image) {
        let p = self.frame_path(fp, t, img.w, img.h, look);
        if let Some(dir) = p.parent()
            && Self::ensure(dir).is_err()
        {
            return;
        }
        let mut bytes = format!("P6\n{} {}\n255\n", img.w, img.h).into_bytes();
        bytes.extend_from_slice(&img.px);
        let _ = write_atomic(&p, &bytes);
    }

    pub fn preview_path(&self, content_id: &str) -> Result<PathBuf, String> {
        let dir = self.root.join("previews");
        Self::ensure(&dir)?;
        let safe: String = content_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        Ok(dir.join(format!("{safe}.mp4")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinecut_perception::video::Shot;

    #[test]
    fn analysis_and_frames_round_trip() {
        let d = std::env::temp_dir().join(format!("cinecut-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let c = Cache::new(d.clone(), "9.0.2");
        assert!(c.video("abc-1").is_none());
        let v = VideoAnalysis {
            version: ANALYSIS_VERSION,
            frames: 3,
            duration: Time::from_secs(1),
            shots: vec![Shot {
                n: 1,
                start: Time::ZERO,
                end: Time::from_secs(1),
                rep: Time::ZERO,
                motion: 1.0,
                luma: 2.0,
                sharpness: Some(120.0),
            }],
            black: vec![],
            frozen: vec![],
            gradual: vec![],
        };
        c.put_video("abc-1", &v).unwrap();
        assert_eq!(c.video("abc-1"), Some(v));
        assert!(c.video_path("abc-1").to_string_lossy().contains("ff9"));
        let img = Image::new(4, 2, [1, 2, 3]);
        c.put_frame("abc-1", Time::from_secs(2), 7, &img);
        assert_eq!(c.frame("abc-1", Time::from_secs(2), 4, 2, 7), Some(img));
        assert!(c.frame("abc-1", Time::from_secs(2), 8, 2, 7).is_none());
        assert!(
            c.frame("abc-1", Time::from_secs(2), 4, 2, 0).is_none(),
            "decoded another way"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn probe_entries_of_another_version_are_probed_again() {
        let d = std::env::temp_dir().join(format!("cinecut-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let file = d.join("a.mp4");
        std::fs::write(&file, b"not media").unwrap();
        let c = Cache::new(d.join("cache"), "9.0.2");
        let media = MediaInfo {
            container: "mov,mp4".into(),
            duration: Time::from_secs(1),
            start: Time::ZERO,
            size_bytes: 9,
            bit_rate: None,
            video: None,
            audio: None,
            audio_streams: 0,
        };
        c.probe_put(&file, "fp-1", &media);
        assert_eq!(c.probe_get(&file), Some(("fp-1".into(), media)));
        // An entry written before probe results were versioned.
        let entry = c.probe_path(&file);
        let old = std::fs::read_to_string(&entry)
            .unwrap()
            .replace(&format!("\"version\":{PROBE_VERSION},"), "");
        assert!(!old.contains("\"version\""), "{old}");
        std::fs::write(&entry, old).unwrap();
        assert!(c.probe_get(&file).is_none(), "metadata is probed again");
        assert_eq!(
            c.unchanged(&file, "fp-1"),
            Some(true),
            "its fingerprint still counts"
        );
        assert_eq!(c.unchanged(&file, "fp-2"), Some(false));
        let _ = std::fs::remove_dir_all(&d);
    }
}

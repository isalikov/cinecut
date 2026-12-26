//! The engine's implementation of the language `Host`: guarded imports and indexed analysis.

use crate::cache::Cache;
use crate::fs::FsPolicy;
use crate::fx::{self, Shelf};
use cinecut_lang::TextFile;
use cinecut_lang::fx::{Bound, FxError};
use cinecut_media::{Backend, CancelToken, probe};
use cinecut_model::fx::ImageFile;
use cinecut_model::project::Asset;
use cinecut_model::text::{FaceChoice, FontFile};
use cinecut_model::time::Time;
use cinecut_model::transcript::Transcript;
use std::path::Path;

/// Largest subtitle file read by `subtitles("…")`.
pub const MAX_SUBTITLE_FILE: u64 = 2 << 20;
/// Largest LUT file read by `lut("…")` (a 65³ `.cube` is about 8 MB).
pub const MAX_LUT_FILE: u64 = 32 << 20;

pub struct EngineHost<'a> {
    pub backend: Option<&'a Backend>,
    pub backend_err: &'a str,
    pub fs: &'a FsPolicy,
    pub base: &'a Path,
    pub cache: &'a Cache,
    pub cancel: &'a CancelToken,
    /// Cache key of the configured transcriber (`None`: no transcripts).
    pub transcript_key: Option<&'a str>,
    /// Fonts and pictures of drawings, kept by the engine between calls.
    pub shelf: &'a mut Shelf,
}

/// Probe (or fetch from cache) an input path that already passed the filesystem policy.
pub fn import_path(
    backend: Option<&Backend>,
    backend_err: &str,
    cache: &Cache,
    p: &Path,
    cancel: &CancelToken,
) -> Result<Asset, String> {
    probe::check_extension(p).map_err(|e| e.to_string())?;
    if let Some((fingerprint, media)) = cache.probe_get(p) {
        return Ok(Asset {
            id: String::new(),
            path: p.to_string_lossy().into_owned(),
            fingerprint,
            media,
            drawing: None,
        });
    }
    let backend = backend.ok_or_else(|| format!("cannot import media: {backend_err}"))?;
    let media = probe::probe(backend, p, cancel)
        .map_err(|e| format!("cannot read '{}': {e}", p.display()))?;
    let fingerprint = probe::fingerprint(p).map_err(|e| e.to_string())?;
    cache.probe_put(p, &fingerprint, &media);
    Ok(Asset {
        id: String::new(),
        path: p.to_string_lossy().into_owned(),
        fingerprint,
        media,
        drawing: None,
    })
}

impl cinecut_lang::Host for EngineHost<'_> {
    fn import(&mut self, path: &str) -> Result<Asset, String> {
        let p = self.fs.input(self.base, path)?;
        import_path(self.backend, self.backend_err, self.cache, &p, self.cancel)
    }

    fn shots(&mut self, asset: &Asset) -> Option<Vec<(Time, Time)>> {
        self.cache
            .video(&asset.fingerprint)
            .map(|v| v.shots.iter().map(|s| (s.start, s.end)).collect())
    }

    fn beats(&mut self, asset: &Asset) -> Option<Vec<Time>> {
        self.cache.audio(&asset.fingerprint).map(|a| a.beats)
    }

    fn transcript(&mut self, asset: &Asset) -> Option<Transcript> {
        self.cache
            .transcript(&asset.fingerprint, self.transcript_key?)
    }

    fn read_subtitles(&mut self, path: &str) -> Result<(String, String), String> {
        let p = self.fs.input(self.base, path)?;
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "srt" && ext != "vtt" {
            return Err(format!("'{path}' is not a subtitle file (.srt or .vtt)"));
        }
        let len = std::fs::metadata(&p).map_err(|e| e.to_string())?.len();
        if len > MAX_SUBTITLE_FILE {
            return Err(format!("'{path}' is larger than {MAX_SUBTITLE_FILE} bytes"));
        }
        let bytes = std::fs::read(&p).map_err(|e| format!("cannot read '{path}': {e}"))?;
        Ok((
            p.to_string_lossy().into_owned(),
            String::from_utf8_lossy(&bytes).into_owned(),
        ))
    }

    fn read_font(&mut self, path: &str, face: Option<&FaceChoice>) -> Result<FontFile, String> {
        let p = self.fs.input(self.base, path)?;
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !["ttf", "otf", "ttc"].contains(&ext.as_str()) {
            return Err(format!("'{path}' is not a font file (.ttf, .otf or .ttc)"));
        }
        let font = cinecut_media::fonts::read(&p, face)?;
        Ok(FontFile {
            fingerprint: probe::fingerprint(&p).map_err(|e| e.to_string())?,
            path: p.to_string_lossy().into_owned(),
            face: font.index(),
            name: font.name().to_string(),
        })
    }

    fn read_lut(&mut self, path: &str) -> Result<(String, String), String> {
        let p = self.fs.input(self.base, path)?;
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "cube" {
            return Err(format!("'{path}' is not a .cube LUT"));
        }
        let len = std::fs::metadata(&p).map_err(|e| e.to_string())?.len();
        if len > MAX_LUT_FILE {
            return Err(format!("'{path}' is larger than {MAX_LUT_FILE} bytes"));
        }
        let text = std::fs::read_to_string(&p).map_err(|e| format!("cannot read '{path}': {e}"))?;
        cinecut_perception::look::parse_cube(&text)
            .map_err(|e| format!("'{path}' is not a usable .cube LUT: {e}"))?;
        let fingerprint = probe::fingerprint(&p).map_err(|e| e.to_string())?;
        Ok((p.to_string_lossy().into_owned(), fingerprint))
    }

    fn read_text(&mut self, path: &str, kind: TextFile) -> Result<String, String> {
        let what = match kind {
            TextFile::Drawing => "an SVG file",
            TextFile::Pack => "a file of effects",
        };
        fx::read_text(
            self.fs,
            self.base,
            path,
            kind.max_bytes(),
            kind.extensions(),
            what,
        )
    }

    fn read_image(&mut self, path: &str) -> Result<ImageFile, String> {
        fx::read_image(self.fs, self.base, path)
    }

    fn check_frame(&mut self, bound: &Bound, at: Time) -> Result<(), FxError> {
        self.shelf.check_frame(self.fs, self.base, bound, at)
    }
}

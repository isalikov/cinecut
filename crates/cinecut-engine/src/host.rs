//! The engine's implementation of the language `Host`: guarded imports and indexed analysis.

use crate::cache::Cache;
use crate::fs::FsPolicy;
use cinecut_core::project::Asset;
use cinecut_core::time::Time;
use cinecut_core::transcript::Transcript;
use cinecut_media::{Backend, CancelToken, probe};
use std::path::Path;

pub struct EngineHost<'a> {
    pub backend: Option<&'a Backend>,
    pub backend_err: &'a str,
    pub fs: &'a FsPolicy,
    pub base: &'a Path,
    pub cache: &'a Cache,
    pub cancel: &'a CancelToken,
    /// Cache key of the configured transcriber (`None`: no transcripts).
    pub transcript_key: Option<&'a str>,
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

    fn transcript(&mut self, asset: &Asset) -> Option<Transcript> {
        self.cache
            .transcript(&asset.fingerprint, self.transcript_key?)
    }
}

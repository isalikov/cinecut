//! Temporary working directories, removed on drop.

use crate::error::MediaError;
use std::path::{Path, PathBuf};

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(prefix: &str) -> Result<TempDir, MediaError> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("cinecut-{prefix}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| MediaError::Io(format!("cannot create '{}': {e}", dir.display())))?;
        Ok(TempDir(dir))
    }

    /// A hidden directory next to `out` (on its file system, where the final file will go).
    pub(crate) fn beside(out: &Path, what: &str) -> Result<TempDir, MediaError> {
        let name = out
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "render".into());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = out.with_file_name(format!(".{name}.{}-{stamp}.{what}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| MediaError::Io(format!("cannot create '{}': {e}", dir.display())))?;
        Ok(TempDir(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

//! Filesystem access boundaries.
//!
//! Every path that comes from a script, a tool call or a project file is resolved against a
//! base directory, canonicalized (resolving `..` and symlinks) and required to lie inside one
//! of the configured roots. Outputs must have an allowed extension, a parent directory inside a
//! root, and must never overwrite a source asset.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct FsPolicy {
    roots: Vec<PathBuf>,
    /// Roots that are read (media, subtitles, LUTs, projects) but never written.
    read_only: Vec<PathBuf>,
    unrestricted: bool,
}

impl FsPolicy {
    /// Restrict access to `roots` (each canonicalized; missing roots are rejected).
    pub fn new(roots: &[PathBuf]) -> Result<FsPolicy, String> {
        if roots.is_empty() {
            return Err("at least one filesystem root is required".into());
        }
        let mut out = Vec::new();
        for r in roots {
            let c = r
                .canonicalize()
                .map_err(|e| format!("root '{}': {e}", r.display()))?;
            if !c.is_dir() {
                return Err(format!("root '{}' is not a directory", r.display()));
            }
            out.push(c);
        }
        Ok(FsPolicy {
            roots: out,
            read_only: Vec::new(),
            unrestricted: false,
        })
    }

    /// Also allow reading (never writing) inside `roots` — where source footage lives.
    pub fn with_read_only(mut self, roots: &[PathBuf]) -> Result<FsPolicy, String> {
        for r in roots {
            let c = r
                .canonicalize()
                .map_err(|e| format!("read root '{}': {e}", r.display()))?;
            if !c.is_dir() {
                return Err(format!("read root '{}' is not a directory", r.display()));
            }
            self.read_only.push(c);
        }
        Ok(self)
    }

    /// No boundary (explicit opt-in, e.g. `--root /`).
    pub fn unrestricted() -> FsPolicy {
        FsPolicy {
            roots: Vec::new(),
            read_only: Vec::new(),
            unrestricted: true,
        }
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn describe(&self) -> String {
        if self.unrestricted {
            "unrestricted".into()
        } else {
            let list = |v: &[PathBuf]| {
                v.iter()
                    .map(|r| r.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if self.read_only.is_empty() {
                list(&self.roots)
            } else {
                format!(
                    "{}; read-only: {}",
                    list(&self.roots),
                    list(&self.read_only)
                )
            }
        }
    }

    fn inside(&self, p: &Path) -> bool {
        self.unrestricted || self.roots.iter().any(|r| p.starts_with(r))
    }

    fn join(base: &Path, p: &str) -> Result<PathBuf, String> {
        if p.is_empty() {
            return Err("empty path".into());
        }
        if p.contains('\0') {
            return Err("path contains a NUL byte".into());
        }
        let raw = Path::new(p);
        Ok(if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            base.join(raw)
        })
    }

    /// Resolve an existing input file.
    pub fn input(&self, base: &Path, p: &str) -> Result<PathBuf, String> {
        let joined = Self::join(base, p)?;
        let c = joined
            .canonicalize()
            .map_err(|e| format!("cannot open '{p}': {e}"))?;
        if !c.is_file() {
            return Err(format!("'{p}' is not a file"));
        }
        if !self.inside(&c) && !self.read_only.iter().any(|r| c.starts_with(r)) {
            let dir = c.parent().unwrap_or(&c).display().to_string();
            return Err(format!(
                "'{p}' is outside the allowed roots ({}). To read footage from '{dir}', start Cinecut with --read-root '{dir}' (for MCP: add both words to the server's args in the agent's MCP config, then restart the agent) or set CINECUT_READ_ROOTS",
                self.describe()
            ));
        }
        Ok(c)
    }

    /// Resolve an output file path: the parent must exist inside a root, the extension must be
    /// one of `exts`, and the file must not be one of `protected` (source media).
    pub fn output(
        &self,
        base: &Path,
        p: &str,
        exts: &[&str],
        protected: &[PathBuf],
    ) -> Result<PathBuf, String> {
        let joined = Self::join(base, p)?;
        let name = joined
            .file_name()
            .ok_or_else(|| format!("'{p}' has no file name"))?
            .to_os_string();
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !exts.contains(&ext.as_str()) {
            return Err(format!(
                "output '{p}' must have one of these extensions: {}",
                exts.join(", ")
            ));
        }
        let parent = joined
            .parent()
            .filter(|x| !x.as_os_str().is_empty())
            .unwrap_or(base);
        let parent = parent
            .canonicalize()
            .map_err(|e| format!("output directory for '{p}' does not exist: {e}"))?;
        let full = parent.join(&name);
        if !self.inside(&full) {
            return Err(format!(
                "output '{p}' is outside the allowed roots ({})",
                self.describe()
            ));
        }
        if full.is_dir() {
            return Err(format!("output '{p}' is a directory"));
        }
        let canon_existing = full.canonicalize().unwrap_or_else(|_| full.clone());
        if protected.iter().any(|s| *s == full || *s == canon_existing) {
            return Err(format!(
                "refusing to overwrite source media '{}'",
                full.display()
            ));
        }
        Ok(full)
    }
}

/// Write a file atomically (temporary sibling + rename).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out".into());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("cannot write '{}': {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot replace '{}': {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cinecut-fs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("in")).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn inputs_stay_inside_roots() {
        let d = tmpdir("in");
        std::fs::write(d.join("in/a.mp4"), b"x").unwrap();
        let outside = d
            .parent()
            .unwrap()
            .join(format!("cinecut-fs-outside-{}.mp4", std::process::id()));
        std::fs::write(&outside, b"x").unwrap();
        let pol = FsPolicy::new(&[d.join("in")]).unwrap();
        assert!(pol.input(&d.join("in"), "a.mp4").is_ok());
        let esc = format!("../../{}", outside.file_name().unwrap().to_string_lossy());
        assert!(
            pol.input(&d.join("in"), &esc)
                .unwrap_err()
                .contains("outside the allowed roots")
        );
        assert!(pol.input(&d.join("in"), outside.to_str().unwrap()).is_err());
        assert!(
            pol.input(&d.join("in"), "missing.mp4")
                .unwrap_err()
                .contains("cannot open")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, d.join("in/link.mp4")).unwrap();
            assert!(
                pol.input(&d.join("in"), "link.mp4").is_err(),
                "symlinks are resolved before the check"
            );
        }
        let _ = std::fs::remove_file(outside);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn outputs_are_checked() {
        let d = tmpdir("out");
        let src = d.join("in/a.mp4");
        std::fs::write(&src, b"x").unwrap();
        let pol = FsPolicy::new(std::slice::from_ref(&d)).unwrap();
        let base = d.join("in");
        assert!(pol.output(&base, "final.mp4", &["mp4"], &[]).is_ok());
        assert!(
            pol.output(&base, "final.exe", &["mp4"], &[])
                .unwrap_err()
                .contains("extensions")
        );
        assert!(
            pol.output(&base, "a.mp4", &["mp4"], std::slice::from_ref(&src))
                .unwrap_err()
                .contains("refusing to overwrite")
        );
        assert!(
            pol.output(&base, "nodir/x.mp4", &["mp4"], &[])
                .unwrap_err()
                .contains("does not exist")
        );
        assert!(
            pol.output(&base, "../../x.mp4", &["mp4"], &[])
                .unwrap_err()
                .contains("outside")
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn atomic_write_replaces() {
        let d = tmpdir("atomic");
        let p = d.join("p.json");
        write_atomic(&p, b"1").unwrap();
        write_atomic(&p, b"2").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"2");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn read_only_roots_are_read_but_never_written() {
        let d = tmpdir("ro");
        std::fs::create_dir_all(d.join("media")).unwrap();
        std::fs::write(d.join("media/a.mp4"), b"x").unwrap();
        let work = d.join("in");
        let without = FsPolicy::new(std::slice::from_ref(&work)).unwrap();
        let err = without.input(&work, "../media/a.mp4").unwrap_err();
        assert!(
            err.contains("--read-root") && err.contains("media"),
            "the error says how to allow it: {err}"
        );
        let pol = without.with_read_only(&[d.join("media")]).unwrap();
        assert!(pol.input(&work, "../media/a.mp4").is_ok());
        assert!(
            pol.output(&work, "../media/b.mp4", &["mp4"], &[])
                .unwrap_err()
                .contains("outside the allowed roots")
        );
        assert!(pol.output(&work, "b.mp4", &["mp4"], &[]).is_ok());
        assert!(pol.describe().contains("read-only:"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}

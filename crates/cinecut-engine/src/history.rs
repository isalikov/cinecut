//! Undo history and checkpoints kept next to the project file, so they survive restarts:
//!
//! ```text
//! <project file>.history/index.json             undo, redo and checkpoints (content ids, revisions)
//! <project file>.history/states/<id>.json       each distinct past state once, as a project file
//! ```
//!
//! The index is rewritten after every change (atomically, after any new state files); states
//! no index entry refers to are removed. Beyond the size cap the oldest history goes first
//! (`Session::forget_oldest`). Projects without a file keep their history in memory only.

use crate::Engine;
use crate::fs::write_atomic;
use cinecut_model::Project;
use cinecut_model::history::{HISTORY_FORMAT, HISTORY_VERSION, HistoryIndex};
use std::path::{Path, PathBuf};

/// Largest total size of the stored states (the project file itself not counted).
pub const HISTORY_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The history directory of a project file: `edit.cinecut` -> `edit.cinecut.history`.
pub fn sidecar(project: &Path) -> PathBuf {
    let mut s = project.as_os_str().to_owned();
    s.push(".history");
    PathBuf::from(s)
}

/// Content ids are 16 lowercase hex digits; anything else in an index is not a file name.
fn is_state_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Engine {
    /// Size cap of the stored history (bytes of state files).
    pub fn set_history_cap(&mut self, bytes: u64) {
        self.history_cap = bytes;
    }

    /// Store the session's history next to the bound project file. Returns a warning when it
    /// could not be written (the edit itself stands).
    pub(crate) fn persist_history(&mut self) -> Option<String> {
        let path = self.project_path.clone()?;
        self.write_history(&path)
            .err()
            .map(|e| format!("WARN history not saved: {e}"))
    }

    fn write_history(&mut self, project: &Path) -> Result<(), String> {
        let dir = sidecar(project);
        let states_dir = dir.join("states");
        std::fs::create_dir_all(&states_dir)
            .map_err(|e| format!("cannot create '{}': {e}", states_dir.display()))?;
        let (index, states, fresh) = loop {
            let (index, states) = self.session.history();
            let mut total = 0u64;
            let mut fresh = Vec::new();
            for (id, p) in &states {
                let file = states_dir.join(format!("{id}.json"));
                match std::fs::metadata(&file) {
                    Ok(m) => total += m.len(),
                    Err(_) => {
                        let json = p.to_json();
                        total += json.len() as u64;
                        fresh.push((file, json));
                    }
                }
            }
            if total <= self.history_cap || !self.session.forget_oldest() {
                break (index, states, fresh);
            }
        };
        for (file, json) in fresh {
            write_atomic(&file, json.as_bytes())?;
        }
        let text = serde_json::to_string_pretty(&index).map_err(|e| e.to_string())?;
        write_atomic(&dir.join("index.json"), text.as_bytes())?;
        if let Ok(entries) = std::fs::read_dir(&states_dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let referenced = name
                    .strip_suffix(".json")
                    .is_some_and(|id| states.contains_key(id));
                if !referenced {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok(())
    }

    /// Bring back the history stored next to the bound project file, if any. Returns a line
    /// for the reply, or `None` when there is none.
    pub(crate) fn load_history(&mut self) -> Option<String> {
        let path = self.project_path.clone()?;
        let dir = sidecar(&path);
        let text = std::fs::read_to_string(dir.join("index.json")).ok()?;
        let index: HistoryIndex = match serde_json::from_str::<HistoryIndex>(&text) {
            Ok(i) if i.format == HISTORY_FORMAT && i.version <= HISTORY_VERSION => i,
            _ => {
                return Some(format!(
                    "WARN history in '{}' is unreadable; starting without it",
                    dir.display()
                ));
            }
        };
        let states = dir.join("states");
        let r = self.session.restore(&index, |id| {
            if !is_state_id(id) {
                return None;
            }
            let text = std::fs::read_to_string(states.join(format!("{id}.json"))).ok()?;
            Project::from_json(&text).ok()
        });
        let mut line = format!(
            "history restored: undo {} redo {} checkpoints {}",
            r.undo, r.redo, r.checkpoints
        );
        if !r.matched {
            line.push_str(" (the project file changed since the history was saved: undo/redo dropped, checkpoints kept)");
        }
        if r.missing > 0 {
            line.push_str(&format!(
                "; {} entries skipped (state files missing)",
                r.missing
            ));
        }
        Some(line)
    }

    /// Where the history is kept, for `tx status`.
    pub(crate) fn history_line(&self) -> String {
        match &self.project_path {
            Some(p) => format!("history: saved in {}", sidecar(p).display()),
            None => "history: in memory only (no project file)".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_sits_next_to_the_project_file() {
        assert_eq!(
            sidecar(Path::new("/w/edit.cinecut")),
            PathBuf::from("/w/edit.cinecut.history")
        );
        assert!(is_state_id("0123456789abcdef"));
        assert!(!is_state_id("../../etc/passwd"));
        assert!(!is_state_id("0123456789ABCDEF"));
    }
}

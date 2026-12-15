//! Transactional project state: revisions, undo/redo and named checkpoints.
//!
//! States are immutable `Arc<Project>` values, so a snapshot is a pointer copy. A
//! transaction clones the current project once into a working copy, mutates it, and either
//! commits it (new revision) or drops it (rollback). Media is never part of a snapshot.

use crate::project::Project;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Maximum undo depth; the oldest states are dropped first.
pub const UNDO_DEPTH: usize = 200;
/// Maximum named checkpoints; the oldest checkpoint is evicted first.
pub const MAX_CHECKPOINTS: usize = 64;

#[derive(Debug, Clone)]
struct Snap {
    project: Arc<Project>,
    rev: u64,
}

#[derive(Debug, Clone)]
struct Checkpoint {
    snap: Snap,
    seq: u64,
}

/// Cloning is cheap: projects are shared snapshots (`Arc`).
#[derive(Debug, Clone)]
pub struct Session {
    project: Arc<Project>,
    rev: u64,
    undo: Vec<Snap>,
    redo: Vec<Snap>,
    checkpoints: BTreeMap<String, Checkpoint>,
    seq: u64,
}

impl Session {
    pub fn new(project: Project) -> Session {
        Session {
            project: Arc::new(project),
            rev: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            checkpoints: BTreeMap::new(),
            seq: 0,
        }
    }

    /// Start a session whose revision numbering continues from `rev`.
    pub fn with_rev(project: Project, rev: u64) -> Session {
        let mut s = Session::new(project);
        s.rev = rev;
        s
    }

    pub fn project(&self) -> &Arc<Project> {
        &self.project
    }

    /// Monotonic revision number; bumped by every commit, undo, redo and rollback.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// A mutable working copy for a transaction.
    pub fn working_copy(&self) -> Project {
        (*self.project).clone()
    }

    /// Commit a working copy as the new state. Returns the new revision. Committing a state
    /// identical to the current one is a no-op and keeps the revision.
    pub fn commit(&mut self, next: Project) -> u64 {
        if *self.project == next {
            return self.rev;
        }
        let prev = Snap {
            project: Arc::clone(&self.project),
            rev: self.rev,
        };
        self.undo.push(prev);
        if self.undo.len() > UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.project = Arc::new(next);
        self.rev += 1;
        self.rev
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> Result<u64, String> {
        let snap = self.undo.pop().ok_or("nothing to undo")?;
        self.redo.push(Snap {
            project: Arc::clone(&self.project),
            rev: self.rev,
        });
        self.project = snap.project;
        self.rev += 1;
        Ok(self.rev)
    }

    pub fn redo(&mut self) -> Result<u64, String> {
        let snap = self.redo.pop().ok_or("nothing to redo")?;
        self.undo.push(Snap {
            project: Arc::clone(&self.project),
            rev: self.rev,
        });
        self.project = snap.project;
        self.rev += 1;
        Ok(self.rev)
    }

    pub fn checkpoint(&mut self, name: &str) -> Result<(), String> {
        if name.is_empty()
            || name.len() > 64
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
        {
            return Err(format!(
                "invalid checkpoint name '{name}' (use 1-64 of [A-Za-z0-9_.-])"
            ));
        }
        if !self.checkpoints.contains_key(name) && self.checkpoints.len() >= MAX_CHECKPOINTS {
            let oldest = self
                .checkpoints
                .iter()
                .min_by_key(|(_, c)| c.seq)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                self.checkpoints.remove(&k);
            }
        }
        self.seq += 1;
        self.checkpoints.insert(
            name.to_string(),
            Checkpoint {
                snap: Snap {
                    project: Arc::clone(&self.project),
                    rev: self.rev,
                },
                seq: self.seq,
            },
        );
        Ok(())
    }

    /// Restore a named checkpoint as a new, undoable state.
    pub fn rollback(&mut self, name: &str) -> Result<u64, String> {
        let cp = self
            .checkpoints
            .get(name)
            .ok_or_else(|| {
                let known: Vec<&str> = self.checkpoints.keys().map(|s| s.as_str()).collect();
                format!(
                    "no checkpoint '{name}' (known: {})",
                    if known.is_empty() {
                        "none".into()
                    } else {
                        known.join(", ")
                    }
                )
            })?
            .snap
            .project
            .clone();
        let next = (*cp).clone();
        if *self.project == next {
            return Ok(self.rev);
        }
        Ok(self.commit(next))
    }

    pub fn checkpoints(&self) -> Vec<(String, u64)> {
        let mut v: Vec<_> = self
            .checkpoints
            .iter()
            .map(|(k, c)| (k.clone(), c.snap.rev))
            .collect();
        v.sort_by_key(|(_, r)| *r);
        v
    }

    pub fn depth(&self) -> (usize, usize) {
        (self.undo.len(), self.redo.len())
    }

    /// Replace the whole state (e.g. after loading a project file); clears history.
    pub fn reset(&mut self, project: Project) {
        self.project = Arc::new(project);
        self.undo.clear();
        self.redo.clear();
        self.checkpoints.clear();
        self.rev += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::Rate;

    fn with_fps(fps: u32) -> Project {
        let mut p = Project::new("h");
        p.settings.fps = Rate::fps(fps);
        p
    }

    #[test]
    fn commit_undo_redo() {
        let mut s = Session::new(with_fps(30));
        assert_eq!(s.commit(with_fps(25)), 1);
        assert_eq!(s.commit(with_fps(24)), 2);
        assert_eq!(s.commit(with_fps(24)), 2, "identical commit is a no-op");
        s.undo().unwrap();
        assert_eq!(s.project().settings.fps, Rate::fps(25));
        s.undo().unwrap();
        assert_eq!(s.project().settings.fps, Rate::fps(30));
        assert!(s.undo().is_err());
        s.redo().unwrap();
        assert_eq!(s.project().settings.fps, Rate::fps(25));
        assert_eq!(s.rev(), 5, "revision is monotonic across undo/redo");
        s.commit(with_fps(60));
        assert!(!s.can_redo(), "a new commit clears redo");
    }

    #[test]
    fn checkpoints_and_fifo_eviction() {
        let mut s = Session::new(with_fps(30));
        s.checkpoint("base").unwrap();
        s.commit(with_fps(25));
        s.rollback("base").unwrap();
        assert_eq!(s.project().settings.fps, Rate::fps(30));
        s.undo().unwrap();
        assert_eq!(
            s.project().settings.fps,
            Rate::fps(25),
            "rollback is undoable"
        );
        assert!(s.rollback("missing").unwrap_err().contains("known: base"));
        assert!(s.checkpoint("bad name").is_err());
        for i in 0..MAX_CHECKPOINTS {
            s.checkpoint(&format!("z{i}")).unwrap();
        }
        let names: Vec<String> = s.checkpoints().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names.len(), MAX_CHECKPOINTS);
        assert!(
            !names.contains(&"base".to_string()),
            "oldest checkpoint is evicted, not the alphabetically first"
        );
        assert!(names.contains(&"z0".to_string()));
    }

    #[test]
    fn undo_depth_is_bounded() {
        let mut s = Session::new(with_fps(1));
        for i in 2..(UNDO_DEPTH as u32 + 20) {
            s.commit(with_fps(i % 200 + 1));
        }
        assert_eq!(s.depth().0, UNDO_DEPTH);
    }
}

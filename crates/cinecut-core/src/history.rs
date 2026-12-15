//! Transactional project state: revisions, undo/redo and named checkpoints.
//!
//! States are immutable `Arc<Project>` values, so a snapshot is a pointer copy. A
//! transaction clones the current project once into a working copy, mutates it, and either
//! commits it (new revision) or drops it (rollback). Media is never part of a snapshot.
//!
//! [`Session::history`] and [`Session::restore`] turn undo/redo and checkpoints into a storable
//! index whose states are named by `Project::content_id`; storing it is the engine's job.

use crate::project::Project;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const HISTORY_FORMAT: &str = "cinecut-history";
pub const HISTORY_VERSION: u32 = 1;

/// Undo/redo and checkpoints of a session, with states named by `Project::content_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryIndex {
    pub format: String,
    pub version: u32,
    /// Content id of the current state (the project file it belongs to).
    pub current: String,
    /// Oldest first; the last entry is the state `undo` returns to.
    pub undo: Vec<HistoryEntry>,
    /// The last entry is the state `redo` returns to.
    pub redo: Vec<HistoryEntry>,
    pub checkpoints: Vec<NamedEntry>,
    /// Checkpoint creation counter (eviction order).
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub state: String,
    pub rev: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedEntry {
    pub name: String,
    pub state: String,
    pub rev: u64,
    pub seq: u64,
}

/// What [`Session::restore`] brought back.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Restored {
    pub undo: usize,
    pub redo: usize,
    pub checkpoints: usize,
    /// The index was written for the current state; otherwise undo and redo were dropped.
    pub matched: bool,
    /// Entries skipped because their state was missing or unreadable.
    pub missing: usize,
}

/// Maximum undo depth; the oldest states are dropped first.
pub const UNDO_DEPTH: usize = 200;
/// Maximum named checkpoints; the oldest checkpoint is evicted first.
pub const MAX_CHECKPOINTS: usize = 64;

#[derive(Debug, Clone)]
struct Snap {
    project: Arc<Project>,
    rev: u64,
    /// `project.content_id()`, computed once.
    id: Arc<str>,
}

impl Snap {
    fn of(project: &Arc<Project>, rev: u64) -> Snap {
        Snap {
            id: project.content_id().into(),
            project: Arc::clone(project),
            rev,
        }
    }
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
        let prev = Snap::of(&self.project, self.rev);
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
        self.redo.push(Snap::of(&self.project, self.rev));
        self.project = snap.project;
        self.rev += 1;
        Ok(self.rev)
    }

    pub fn redo(&mut self) -> Result<u64, String> {
        let snap = self.redo.pop().ok_or("nothing to redo")?;
        self.undo.push(Snap::of(&self.project, self.rev));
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
                snap: Snap::of(&self.project, self.rev),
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

    /// The history as an index plus every state it refers to, by content id (the current
    /// state is not included: it is the project itself).
    pub fn history(&self) -> (HistoryIndex, BTreeMap<String, Arc<Project>>) {
        let mut states = BTreeMap::new();
        let mut entry = |snap: &Snap| {
            states
                .entry(snap.id.to_string())
                .or_insert_with(|| Arc::clone(&snap.project));
            HistoryEntry {
                state: snap.id.to_string(),
                rev: snap.rev,
            }
        };
        let undo = self.undo.iter().map(&mut entry).collect();
        let redo = self.redo.iter().map(&mut entry).collect();
        let mut checkpoints: Vec<NamedEntry> = self
            .checkpoints
            .iter()
            .map(|(name, c)| {
                let e = entry(&c.snap);
                NamedEntry {
                    name: name.clone(),
                    state: e.state,
                    rev: e.rev,
                    seq: c.seq,
                }
            })
            .collect();
        checkpoints.sort_by_key(|c| c.seq);
        let index = HistoryIndex {
            format: HISTORY_FORMAT.into(),
            version: HISTORY_VERSION,
            current: self.project.content_id(),
            undo,
            redo,
            checkpoints,
            seq: self.seq,
        };
        (index, states)
    }

    /// Restore a stored history into this session (which holds the project it was stored
    /// with). Checkpoints always come back; undo and redo only when the index was written for
    /// the current state — otherwise the project changed since, and they would lead from a
    /// state that is no longer here. Entries whose state `load` cannot provide are skipped.
    /// Revision numbers above the current one are clamped below it.
    pub fn restore(
        &mut self,
        index: &HistoryIndex,
        load: impl Fn(&str) -> Option<Project>,
    ) -> Restored {
        let mut out = Restored {
            matched: index.current == self.project.content_id(),
            ..Restored::default()
        };
        let mut cache: BTreeMap<String, Option<Arc<Project>>> = BTreeMap::new();
        let mut get = |id: &str| {
            cache
                .entry(id.to_string())
                .or_insert_with(|| load(id).map(Arc::new))
                .clone()
                .map(|p| (p, Arc::<str>::from(id)))
        };
        let rev = self.rev;
        let snap = |(project, id): (Arc<Project>, Arc<str>), r: u64| Snap {
            project,
            rev: r.min(rev.saturating_sub(1)),
            id,
        };
        if out.matched {
            for (list, target) in [(&index.undo, &mut self.undo), (&index.redo, &mut self.redo)] {
                target.clear();
                for e in list {
                    match get(&e.state) {
                        Some(p) => target.push(snap(p, e.rev)),
                        None => out.missing += 1,
                    }
                }
            }
            let extra = self.undo.len().saturating_sub(UNDO_DEPTH);
            self.undo.drain(..extra);
            out.undo = self.undo.len();
            out.redo = self.redo.len();
        }
        self.checkpoints.clear();
        for c in index.checkpoints.iter().rev().take(MAX_CHECKPOINTS) {
            match get(&c.state) {
                Some(p) => {
                    self.checkpoints.insert(
                        c.name.clone(),
                        Checkpoint {
                            snap: snap(p, c.rev),
                            seq: c.seq,
                        },
                    );
                }
                None => out.missing += 1,
            }
        }
        self.seq = self.seq.max(index.seq);
        out.checkpoints = self.checkpoints.len();
        out
    }

    /// Drop the history entry least likely to be needed, to make it smaller: the oldest undo
    /// state, else the farthest redo state, else the oldest checkpoint. False when the history
    /// is empty.
    pub fn forget_oldest(&mut self) -> bool {
        if !self.undo.is_empty() {
            self.undo.remove(0);
        } else if !self.redo.is_empty() {
            self.redo.remove(0);
        } else if let Some(k) = self
            .checkpoints
            .iter()
            .min_by_key(|(_, c)| c.seq)
            .map(|(k, _)| k.clone())
        {
            self.checkpoints.remove(&k);
        } else {
            return false;
        }
        true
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
    fn history_round_trips_and_needs_the_same_current_state() {
        let mut s = Session::new(with_fps(30));
        s.commit(with_fps(25));
        s.checkpoint("v1").unwrap();
        s.commit(with_fps(24));
        s.commit(with_fps(60));
        s.undo().unwrap();
        let (index, states) = s.history();
        assert_eq!(
            (index.undo.len(), index.redo.len(), index.checkpoints.len()),
            (2, 1, 1)
        );
        assert_eq!(
            states.len(),
            3,
            "30, 25 (undo and checkpoint share it) and 60"
        );
        let load = |id: &str| states.get(id).map(|p| (**p).clone());
        // A new session over the same project file gets everything back.
        let mut t = Session::with_rev(with_fps(24), s.rev());
        let r = t.restore(&index, load);
        assert_eq!(
            (r.undo, r.redo, r.checkpoints, r.matched, r.missing),
            (2, 1, 1, true, 0)
        );
        t.redo().unwrap();
        assert_eq!(t.project().settings.fps, Rate::fps(60));
        t.undo().unwrap();
        t.undo().unwrap();
        assert_eq!(t.project().settings.fps, Rate::fps(25));
        t.rollback("v1").unwrap();
        // The project file changed since: only checkpoints come back.
        let mut u = Session::with_rev(with_fps(50), 9);
        let r = u.restore(&index, |id| states.get(id).map(|p| (**p).clone()));
        assert_eq!((r.undo, r.redo, r.checkpoints, r.matched), (0, 0, 1, false));
        u.rollback("v1").unwrap();
        assert_eq!(u.project().settings.fps, Rate::fps(25));
        // Missing state files are skipped.
        let mut v = Session::with_rev(with_fps(24), 9);
        let r = v.restore(&index, |_| None);
        assert_eq!((r.undo, r.checkpoints, r.missing), (0, 0, 4));
        // Forgetting goes oldest undo first, then redo, then checkpoints.
        assert_eq!(t.depth(), (1, 2));
        assert!(t.forget_oldest());
        assert_eq!(t.depth(), (0, 2));
        assert!(t.forget_oldest() && t.forget_oldest());
        assert_eq!((t.depth(), t.checkpoints().len()), ((0, 0), 1));
        assert!(t.forget_oldest() && !t.forget_oldest());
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

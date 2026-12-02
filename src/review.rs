//! Review queue (`/config/review.json`): units that could not be identified with confidence
//! and wait for a human in the web UI, plus files the user dismissed.
//!
//! The queue is small and rewritten atomically (temp file + rename) on every change.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::Kind;
use crate::template::Vars;

/// A source file and its fingerprint when it was held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldFile {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: u64,
}

impl HeldFile {
    pub fn new(path: &Path, fp: (u64, u64)) -> Self {
        Self {
            path: path.to_path_buf(),
            size: fp.0,
            mtime_ns: fp.1,
        }
    }
    fn is(&self, path: &Path, fp: (u64, u64)) -> bool {
        self.path == path && (self.size, self.mtime_ns) == fp
    }
}

/// Why a unit was held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "detail", rename_all = "snake_case")]
pub enum HoldReason {
    /// The name could not be parsed.
    Unidentified(String),
    /// The metadata provider found no clear match.
    NoMatch,
    /// The metadata lookup failed. Retried automatically the next time the unit is scanned.
    LookupFailed(String),
    /// The naming format could not be rendered.
    Render(String),
    /// The file action failed.
    Action(String),
    /// Added by hand (manual import): the user supplies the metadata.
    Manual,
}

impl HoldReason {
    /// Reasons that may go away by themselves and are retried on the next scan.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::LookupFailed(_))
    }
}

impl std::fmt::Display for HoldReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unidentified(why) => write!(f, "not identified: {why}"),
            Self::NoMatch => f.write_str("no clear metadata match"),
            Self::LookupFailed(e) => write!(f, "metadata lookup failed: {e}"),
            Self::Render(e) => write!(f, "cannot build the name: {e}"),
            Self::Action(e) => write!(f, "action failed: {e}"),
            Self::Manual => f.write_str("added by hand"),
        }
    }
}

/// One unit waiting for review: a single file, or a multi-file audiobook folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewItem {
    pub id: u64,
    /// Unix timestamp (seconds) when it was held.
    pub ts: u64,
    /// Input folder of the watch it belongs to.
    pub watch_input: PathBuf,
    /// The file, or the audiobook folder.
    pub unit: PathBuf,
    /// The source files (one for a single file).
    pub files: Vec<HeldFile>,
    /// `unit` is an audiobook folder that moves as one.
    #[serde(default)]
    pub book_dir: bool,
    pub kind: Kind,
    /// Variables as identified (may be incomplete).
    pub vars: Vars,
    pub reason: HoldReason,
    /// Where it would have gone, if a destination could be rendered.
    #[serde(default)]
    pub proposed: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    items: Vec<ReviewItem>,
    /// Files the user chose to leave alone.
    #[serde(default)]
    dismissed: Vec<HeldFile>,
}

#[derive(Debug, Default)]
pub struct ReviewQueue {
    path: Option<PathBuf>,
    writable: bool,
    state: State,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl ReviewQueue {
    /// A queue kept in memory only (dry runs, tests).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Load the queue at `path` (missing = empty). With `writable`, changes are saved there.
    pub fn open(path: &Path, writable: bool) -> Result<Self> {
        let state = match fs::read(path) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("invalid review file {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        Ok(Self {
            path: Some(path.to_path_buf()),
            writable,
            state,
        })
    }

    fn save(&self) -> Result<()> {
        let Some(p) = self.path.as_ref().filter(|_| self.writable) else {
            return Ok(());
        };
        if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let tmp = p.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&self.state)?)
            .with_context(|| format!("cannot write {}", tmp.display()))?;
        fs::rename(&tmp, p).with_context(|| format!("cannot write {}", p.display()))?;
        Ok(())
    }

    /// Items waiting for review, oldest first.
    pub fn items(&self) -> &[ReviewItem] {
        &self.state.items
    }

    pub fn get(&self, id: u64) -> Option<&ReviewItem> {
        self.state.items.iter().find(|i| i.id == id)
    }

    /// Add an item (its `id` and `ts` are assigned here) and return its id. Earlier items
    /// for any of the same files are replaced, and the files are no longer dismissed.
    pub fn add(&mut self, mut item: ReviewItem) -> Result<u64> {
        self.state.next_id = self.state.next_id.max(1);
        item.id = self.state.next_id;
        item.ts = now();
        self.state.next_id += 1;
        let paths: Vec<&Path> = item.files.iter().map(|f| f.path.as_path()).collect();
        self.state
            .items
            .retain(|i| !i.files.iter().any(|f| paths.contains(&f.path.as_path())));
        self.state
            .dismissed
            .retain(|d| !paths.contains(&d.path.as_path()));
        let id = item.id;
        self.state.items.push(item);
        self.save()?;
        Ok(id)
    }

    /// Remove an item; returns it.
    pub fn remove(&mut self, id: u64) -> Result<Option<ReviewItem>> {
        let Some(pos) = self.state.items.iter().position(|i| i.id == id) else {
            return Ok(None);
        };
        let item = self.state.items.remove(pos);
        self.save()?;
        Ok(Some(item))
    }

    /// Remove every item that holds any of `files` (they were placed some other way).
    pub fn release(&mut self, files: &[HeldFile]) -> Result<()> {
        let before = self.state.items.len();
        self.state.items.retain(|i| {
            !i.files
                .iter()
                .any(|f| files.iter().any(|g| g.path == f.path))
        });
        if self.state.items.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// The item holding this exact source (same path, size and mtime).
    pub fn held(&self, src: &Path, fp: (u64, u64)) -> Option<&ReviewItem> {
        self.state
            .items
            .iter()
            .find(|i| i.files.iter().any(|f| f.is(src, fp)))
    }

    /// Drop items that hold an older version of `src` (the file changed since it was held).
    pub fn forget_stale(&mut self, src: &Path, fp: (u64, u64)) -> Result<()> {
        let before = self.state.items.len();
        self.state
            .items
            .retain(|i| !i.files.iter().any(|f| f.path == src && !f.is(src, fp)));
        if self.state.items.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// Did the user dismiss this exact source?
    pub fn is_dismissed(&self, src: &Path, fp: (u64, u64)) -> bool {
        self.state.dismissed.iter().any(|f| f.is(src, fp))
    }

    /// Remove an item and remember its files as dismissed, so they are not held again.
    pub fn dismiss(&mut self, id: u64) -> Result<Option<ReviewItem>> {
        let Some(pos) = self.state.items.iter().position(|i| i.id == id) else {
            return Ok(None);
        };
        let item = self.state.items.remove(pos);
        self.state
            .dismissed
            .retain(|d| !item.files.iter().any(|f| f.path == d.path));
        self.state.dismissed.extend(item.files.iter().cloned());
        self.save()?;
        Ok(Some(item))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str) -> ReviewItem {
        ReviewItem {
            id: 0,
            ts: 0,
            watch_input: "/in".into(),
            unit: path.into(),
            files: vec![HeldFile::new(Path::new(path), (1, 2))],
            book_dir: false,
            kind: Kind::Movie,
            vars: Vars::new(),
            reason: HoldReason::NoMatch,
            proposed: None,
        }
    }

    #[test]
    fn persists_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("review.json");
        let mut q = ReviewQueue::open(&p, true).unwrap();
        let a = q.add(item("/in/a.mkv")).unwrap();
        let b = q.add(item("/in/a.mkv")).unwrap();
        assert_ne!(a, b);
        assert_eq!(q.items().len(), 1);
        q.add(item("/in/b.mkv")).unwrap();

        let q = ReviewQueue::open(&p, true).unwrap();
        assert_eq!(q.items().len(), 2);
        assert!(q.held(Path::new("/in/a.mkv"), (1, 2)).is_some());
        assert!(q.held(Path::new("/in/a.mkv"), (1, 3)).is_none());
    }

    #[test]
    fn dismiss_and_stale() {
        let mut q = ReviewQueue::in_memory();
        let a = q.add(item("/in/a.mkv")).unwrap();
        q.add(item("/in/b.mkv")).unwrap();
        q.dismiss(a).unwrap();
        assert!(q.is_dismissed(Path::new("/in/a.mkv"), (1, 2)));
        assert!(!q.is_dismissed(Path::new("/in/a.mkv"), (9, 9)));
        q.forget_stale(Path::new("/in/b.mkv"), (1, 2)).unwrap();
        assert_eq!(q.items().len(), 1);
        q.forget_stale(Path::new("/in/b.mkv"), (5, 2)).unwrap();
        assert!(q.items().is_empty());
    }
}

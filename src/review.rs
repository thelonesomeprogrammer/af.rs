//! Review queue: units that could not be identified with confidence and wait for a human in
//! the web UI, plus files the user dismissed. Stored in the `review_item` and `dismissed`
//! tables of the database ([`crate::store`]); older versions used `/config/review.json`, which
//! [`import_legacy`] reads once.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::Kind;
use crate::store::{self, Op, Store};
use crate::template::Vars;

const NEXT_ID: &str = "review_id";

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
    store: Option<Arc<Store>>,
    writable: bool,
    state: State,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Import a legacy `review.json` into the store (one-time). Returns the number of items.
pub(crate) fn import_legacy(store: &Store, path: &Path) -> Result<usize> {
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let state: State = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid review file {}", path.display()))?;
    let mut ops = Vec::new();
    for it in &state.items {
        ops.push(Op::put(
            store::REVIEW,
            &it.id.to_string(),
            it.id as i64,
            it,
        )?);
    }
    for d in &state.dismissed {
        ops.push(Op::put(store::DISMISSED, &path_key(&d.path), 0, d)?);
    }
    let next = state
        .items
        .iter()
        .map(|i| i.id + 1)
        .fold(state.next_id, u64::max);
    ops.push(Op::counter(NEXT_ID, next.max(store.counter(NEXT_ID)?)));
    store.write(ops)?;
    Ok(state.items.len())
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl ReviewQueue {
    /// A queue kept in memory only (dry runs, tests).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Load the queue from `store`. With `writable`, changes are saved there.
    pub fn open(store: Arc<Store>, writable: bool) -> Result<Self> {
        let state = State {
            next_id: store.counter(NEXT_ID)?,
            items: store.all(store::REVIEW)?,
            dismissed: store.all(store::DISMISSED)?,
        };
        Ok(Self {
            store: Some(store),
            writable,
            state,
        })
    }

    /// Save `ops` in one transaction (nothing in memory-only or read-only queues).
    fn commit(&self, ops: Vec<Op>) -> Result<()> {
        match self.store.as_deref().filter(|_| self.writable) {
            Some(s) => s.write(ops),
            None => Ok(()),
        }
    }

    /// Take the items matching `pred` out of memory; returns the deletes to save.
    fn take_where(&mut self, pred: impl Fn(&ReviewItem) -> bool) -> Vec<Op> {
        let mut ops = Vec::new();
        self.state.items.retain(|i| {
            let gone = pred(i);
            if gone {
                ops.push(Op::delete(store::REVIEW, &i.id.to_string()));
            }
            !gone
        });
        ops
    }

    fn remove_where(&mut self, pred: impl Fn(&ReviewItem) -> bool) -> Result<()> {
        let ops = self.take_where(pred);
        self.commit(ops)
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
        let paths: Vec<PathBuf> = item.files.iter().map(|f| f.path.clone()).collect();
        let mut ops = self.take_where(|i| i.files.iter().any(|f| paths.contains(&f.path)));
        self.state.dismissed.retain(|d| {
            let undismiss = paths.contains(&d.path);
            if undismiss {
                ops.push(Op::delete(store::DISMISSED, &path_key(&d.path)));
            }
            !undismiss
        });
        ops.push(Op::put(
            store::REVIEW,
            &item.id.to_string(),
            item.id as i64,
            &item,
        )?);
        ops.push(Op::counter(NEXT_ID, self.state.next_id));
        self.commit(ops)?;
        let id = item.id;
        self.state.items.push(item);
        Ok(id)
    }

    /// Remove an item; returns it.
    pub fn remove(&mut self, id: u64) -> Result<Option<ReviewItem>> {
        let Some(pos) = self.state.items.iter().position(|i| i.id == id) else {
            return Ok(None);
        };
        let item = self.state.items.remove(pos);
        self.commit(vec![Op::delete(store::REVIEW, &id.to_string())])?;
        Ok(Some(item))
    }

    /// Remove every item that holds any of `files` (they were placed some other way).
    pub fn release(&mut self, files: &[HeldFile]) -> Result<()> {
        self.remove_where(|i| {
            i.files
                .iter()
                .any(|f| files.iter().any(|g| g.path == f.path))
        })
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
        self.remove_where(|i| i.files.iter().any(|f| f.path == src && !f.is(src, fp)))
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
        let mut ops = vec![Op::delete(store::REVIEW, &id.to_string())];
        // Keyed by path, so this replaces an older fingerprint of the same file.
        for f in &item.files {
            ops.push(Op::put(store::DISMISSED, &path_key(&f.path), 0, f)?);
        }
        self.commit(ops)?;
        self.state
            .dismissed
            .retain(|d| !item.files.iter().any(|f| f.path == d.path));
        self.state.dismissed.extend(item.files.iter().cloned());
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
        let p = dir.path().join("afrs.db");
        let store = Arc::new(Store::open(&p).unwrap());
        let mut q = ReviewQueue::open(store.clone(), true).unwrap();
        let a = q.add(item("/in/a.mkv")).unwrap();
        let b = q.add(item("/in/a.mkv")).unwrap();
        assert_ne!(a, b);
        assert_eq!(q.items().len(), 1);
        q.add(item("/in/b.mkv")).unwrap();
        drop((q, store));

        let store = Arc::new(Store::open(&p).unwrap());
        let mut q = ReviewQueue::open(store.clone(), true).unwrap();
        assert_eq!(q.items().len(), 2);
        assert!(q.held(Path::new("/in/a.mkv"), (1, 2)).is_some());
        assert!(q.held(Path::new("/in/a.mkv"), (1, 3)).is_none());
        let c = q.add(item("/in/c.mkv")).unwrap();
        assert!(c > b, "ids keep counting after a restart");
        q.dismiss(c).unwrap();
        let q = ReviewQueue::open(store, true).unwrap();
        assert_eq!(q.items().len(), 2);
        assert!(q.is_dismissed(Path::new("/in/c.mkv"), (1, 2)));
    }

    #[test]
    fn legacy_import() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("review.json");
        let mut it = item("/in/a.mkv");
        it.id = 9;
        let state = State {
            next_id: 10,
            items: vec![it],
            dismissed: vec![HeldFile::new(Path::new("/in/d.mkv"), (3, 4))],
        };
        fs::write(&p, serde_json::to_vec(&state).unwrap()).unwrap();
        let store = Arc::new(Store::memory().unwrap());
        assert_eq!(import_legacy(&store, &p).unwrap(), 1);
        let mut q = ReviewQueue::open(store, true).unwrap();
        assert_eq!(q.items()[0].id, 9);
        assert!(q.is_dismissed(Path::new("/in/d.mkv"), (3, 4)));
        assert_eq!(q.add(item("/in/b.mkv")).unwrap(), 10);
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

//! Operation journal, stored in the `journal` table of the database ([`crate::store`]).
//!
//! The journal serves two purposes:
//! * it remembers which sources were already handled, so a rescan does not process a file
//!   twice, even with `conflict = "rename_suffix"`
//! * it lets `afrs undo` (or the History page) revert whole batches. A batch is one main file
//!   plus its extras, or one audiobook folder.
//!
//! An undone operation is deleted from the table; the id counters live in the `counter` table
//! so ids are never reused. Older versions kept the journal in `journal.jsonl` (one JSON
//! object per line, with `{"undo":id}` markers); [`read_legacy`] reads that format for the
//! one-time import.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::action::Executor;
use crate::config::{Action, Conflict};
use crate::store::{self, Op, Store};

const NEXT_ID: &str = "journal_id";
const NEXT_BATCH: &str = "journal_batch";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub batch: u64,
    /// Unix timestamp (seconds) of the operation.
    pub ts: u64,
    pub action: Action,
    pub src: PathBuf,
    pub dst: PathBuf,
    /// Library root (watch output). `undo` removes directories it emptied, up to but excluding this root.
    pub root: PathBuf,
    /// Source size and mtime (ns) when processed; used to recognise an unchanged source.
    pub size: u64,
    pub mtime_ns: u64,
    /// An existing destination was overwritten. Undo cannot restore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Record {
    Op(Entry),
    Undo { undo: u64 },
}

/// Size + mtime fingerprint of a source file.
pub fn fingerprint(path: &Path) -> Option<(u64, u64)> {
    let m = fs::metadata(path).ok()?;
    let ns = (m.mtime().max(0) as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(m.mtime_nsec().max(0) as u64);
    Some((m.len(), ns))
}

#[derive(Debug)]
pub struct Journal {
    /// Where changes are saved (`None`, or not `writable`: memory only).
    store: Option<Arc<Store>>,
    writable: bool,
    /// Active (not undone) operations, in order.
    ops: Vec<Entry>,
    by_src: HashMap<PathBuf, Vec<usize>>,
    next_id: u64,
    next_batch: u64,
}

/// What `undo` did with one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undone {
    Removed(PathBuf),
    MovedBack { from: PathBuf, to: PathBuf },
    Missing(PathBuf),
}

/// Active entries of a legacy `journal.jsonl`, plus the next free id and batch.
pub fn read_legacy(path: &Path) -> Result<(Vec<Entry>, u64, u64)> {
    let f = File::open(path).with_context(|| format!("cannot read journal {}", path.display()))?;
    let mut undone = std::collections::HashSet::new();
    let mut ops = Vec::new();
    for (n, line) in BufReader::new(f).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Record>(&line) {
            Ok(Record::Op(e)) => ops.push(e),
            Ok(Record::Undo { undo }) => {
                undone.insert(undo);
            }
            // A torn final line after a crash must not brick the service.
            Err(e) => tracing::warn!(
                "{}:{}: ignoring unreadable journal line: {e}",
                path.display(),
                n + 1
            ),
        }
    }
    let (mut next_id, mut next_batch) = (1, 1);
    for e in &ops {
        next_id = next_id.max(e.id + 1);
        next_batch = next_batch.max(e.batch + 1);
    }
    ops.retain(|e| !undone.contains(&e.id));
    Ok((ops, next_id, next_batch))
}

/// Write legacy entries into the store (one-time import).
pub(crate) fn import_legacy(store: &Store, path: &Path) -> Result<usize> {
    let (ops, next_id, next_batch) = read_legacy(path)?;
    let mut w = ops
        .iter()
        .map(|e| Op::put(store::JOURNAL, &e.id.to_string(), e.id as i64, e))
        .collect::<Result<Vec<_>>>()?;
    w.push(Op::counter(NEXT_ID, next_id.max(store.counter(NEXT_ID)?)));
    w.push(Op::counter(
        NEXT_BATCH,
        next_batch.max(store.counter(NEXT_BATCH)?),
    ));
    store.write(w)?;
    Ok(ops.len())
}

impl Journal {
    /// A journal that keeps state in memory only (dry runs, tests).
    pub fn in_memory() -> Self {
        Self {
            store: None,
            writable: false,
            ops: Vec::new(),
            by_src: HashMap::new(),
            next_id: 1,
            next_batch: 1,
        }
    }

    /// Load the journal from `store`. With `writable`, new operations and undos are saved there.
    pub fn open(store: Arc<Store>, writable: bool) -> Result<Self> {
        let mut j = Self::in_memory();
        let ops: Vec<Entry> = store.all(store::JOURNAL)?;
        j.next_id = store.counter(NEXT_ID)?.max(1);
        j.next_batch = store.counter(NEXT_BATCH)?.max(1);
        for e in ops {
            j.next_id = j.next_id.max(e.id + 1);
            j.next_batch = j.next_batch.max(e.batch + 1);
            j.push(e);
        }
        j.store = Some(store);
        j.writable = writable;
        Ok(j)
    }

    fn push(&mut self, e: Entry) {
        self.by_src
            .entry(e.src.clone())
            .or_default()
            .push(self.ops.len());
        self.ops.push(e);
    }

    fn save(&self) -> Option<&Store> {
        self.store.as_deref().filter(|_| self.writable)
    }

    /// Persist a new operation (and the counters past it).
    fn append(&self, e: &Entry) -> Result<()> {
        if let Some(s) = self.save() {
            s.write(vec![
                Op::put(store::JOURNAL, &e.id.to_string(), e.id as i64, e)?,
                Op::counter(NEXT_ID, self.next_id),
                Op::counter(NEXT_BATCH, self.next_batch),
            ])?;
        }
        Ok(())
    }

    fn append_undo(&self, id: u64) -> Result<()> {
        if let Some(s) = self.save() {
            s.delete(store::JOURNAL, &id.to_string())?;
        }
        Ok(())
    }

    /// Active operations, oldest first.
    pub fn entries(&self) -> &[Entry] {
        &self.ops
    }

    /// Start a new batch and return its id.
    pub fn begin_batch(&mut self) -> u64 {
        let b = self.next_batch;
        self.next_batch += 1;
        b
    }

    /// Record a completed operation.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        batch: u64,
        action: Action,
        src: &Path,
        dst: &Path,
        root: &Path,
        fp: (u64, u64),
        replaced: bool,
    ) -> Result<()> {
        let e = Entry {
            id: self.next_id,
            batch,
            ts: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            action,
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            root: root.to_path_buf(),
            size: fp.0,
            mtime_ns: fp.1,
            replaced,
        };
        self.next_id += 1;
        self.append(&e)?;
        self.push(e);
        Ok(())
    }

    /// The earlier operation that already handled this exact source (same path, size and
    /// mtime), if its destination still exists.
    pub fn already_processed(&self, src: &Path, fp: (u64, u64)) -> Option<&Entry> {
        self.by_src
            .get(src)?
            .iter()
            .rev()
            .map(|&i| &self.ops[i])
            .find(|e| (e.size, e.mtime_ns) == fp && fs::symlink_metadata(&e.dst).is_ok())
    }

    /// Revert the last `n` batches, newest first.
    pub fn undo(&mut self, n: usize, exec: &Executor) -> Result<Vec<Undone>> {
        let mut batches: Vec<u64> = self.ops.iter().map(|e| e.batch).collect();
        batches.dedup();
        let targets: Vec<u64> = batches.into_iter().rev().take(n).collect();
        let mut done = Vec::new();
        for batch in targets {
            done.extend(self.undo_batch(batch, exec)?);
        }
        Ok(done)
    }

    /// Revert one batch (its operations newest first). Unknown batches revert nothing.
    pub fn undo_batch(&mut self, batch: u64, exec: &Executor) -> Result<Vec<Undone>> {
        let ids: Vec<usize> = (0..self.ops.len())
            .rev()
            .filter(|&i| self.ops[i].batch == batch)
            .collect();
        let mut done = Vec::new();
        for i in ids {
            let e = self.ops[i].clone();
            let r =
                undo_one(&e, exec).with_context(|| format!("cannot undo {}", e.dst.display()))?;
            if e.replaced {
                tracing::warn!(
                    "{} had replaced an existing file; that file cannot be restored",
                    e.dst.display()
                );
            }
            self.append_undo(e.id)?;
            done.push(r);
        }
        self.ops.retain(|e| e.batch != batch);
        self.reindex();
        Ok(done)
    }

    fn reindex(&mut self) {
        self.by_src.clear();
        for (i, e) in self.ops.iter().enumerate() {
            self.by_src.entry(e.src.clone()).or_default().push(i);
        }
    }
}

fn undo_one(e: &Entry, exec: &Executor) -> Result<Undone> {
    let Ok(dmeta) = fs::symlink_metadata(&e.dst) else {
        return Ok(Undone::Missing(e.dst.clone()));
    };
    let src_exists = fs::symlink_metadata(&e.src).is_ok();
    let result = match e.action {
        Action::Symlink if dmeta.file_type().is_symlink() => {
            fs::remove_file(&e.dst)?;
            Undone::Removed(e.dst.clone())
        }
        // The library copy is redundant only while the source still exists. Otherwise move it back.
        Action::Hardlink | Action::Copy | Action::Symlink if src_exists => {
            fs::remove_file(&e.dst)?;
            Undone::Removed(e.dst.clone())
        }
        _ => {
            if src_exists {
                anyhow::bail!(
                    "both {} and {} exist; not overwriting the source",
                    e.src.display(),
                    e.dst.display()
                );
            }
            exec.execute(&e.dst, &e.src, Action::Move, Conflict::Skip)?;
            Undone::MovedBack {
                from: e.dst.clone(),
                to: e.src.clone(),
            }
        }
    };
    remove_empty_parents(&e.dst, &e.root);
    Ok(result)
}

/// Remove now-empty directories above `path`, stopping before `root`.
fn remove_empty_parents(path: &Path, root: &Path) {
    let mut dir = path.parent();
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) || fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_roundtrip_and_dedup() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.mkv");
        let dst = d.path().join("lib/a.mkv");
        fs::write(&src, b"x").unwrap();
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::hard_link(&src, &dst).unwrap();
        let db = d.path().join("cfg/afrs.db");
        let fp = fingerprint(&src).unwrap();
        {
            let mut j = Journal::open(Arc::new(Store::open(&db).unwrap()), true).unwrap();
            let b = j.begin_batch();
            j.record(
                b,
                Action::Hardlink,
                &src,
                &dst,
                &d.path().join("lib"),
                fp,
                false,
            )
            .unwrap();
        }
        let j = Journal::open(Arc::new(Store::open(&db).unwrap()), false).unwrap();
        assert_eq!(j.entries().len(), 1);
        assert!(j.already_processed(&src, fp).is_some());
        assert!(
            j.already_processed(&src, (fp.0 + 1, fp.1)).is_none(),
            "a changed size is a new file"
        );
        assert_eq!(j.next_batch, 2);
    }

    #[test]
    fn legacy_torn_lines_are_ignored() {
        let d = tempfile::tempdir().unwrap();
        let jp = d.path().join("j.jsonl");
        let op = r#"{"id":4,"batch":2,"ts":0,"action":"copy","src":"/a","dst":"/b","root":"/","size":1,"mtime_ns":2}"#;
        let op5 = op.replace("\"id\":4", "\"id\":5");
        fs::write(
            &jp,
            format!("{op}\n{op5}\n{{\"undo\":5}}\n{{\"id\":1,\"bat"),
        )
        .unwrap();
        let (ops, next_id, next_batch) = read_legacy(&jp).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!((next_id, next_batch), (6, 3));

        let store = Arc::new(Store::memory().unwrap());
        assert_eq!(import_legacy(&store, &jp).unwrap(), 1);
        let mut j = Journal::open(store, true).unwrap();
        assert_eq!(j.entries()[0].id, 4);
        assert_eq!(j.begin_batch(), 3);
        assert_eq!(j.next_id, 6, "undone ids are not reused");
    }

    #[test]
    fn undo_hardlink_and_move() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("lib");
        let exec = Executor::default();
        let db = d.path().join("afrs.db");
        let store = Arc::new(Store::open(&db).unwrap());
        let mut j = Journal::open(store.clone(), true).unwrap();

        let a = d.path().join("in/a.mkv");
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::write(&a, b"a").unwrap();
        let a_dst = root.join("A/Season 1/a.mkv");
        exec.execute(&a, &a_dst, Action::Hardlink, Conflict::Skip)
            .unwrap();
        let b1 = j.begin_batch();
        j.record(
            b1,
            Action::Hardlink,
            &a,
            &a_dst,
            &root,
            fingerprint(&a).unwrap(),
            false,
        )
        .unwrap();

        let b = d.path().join("in/b.mkv");
        fs::write(&b, b"b").unwrap();
        let fp = fingerprint(&b).unwrap();
        let b_dst = root.join("B/b.mkv");
        exec.execute(&b, &b_dst, Action::Move, Conflict::Skip)
            .unwrap();
        let b2 = j.begin_batch();
        j.record(b2, Action::Move, &b, &b_dst, &root, fp, false)
            .unwrap();

        // The newest batch (the move) is reverted first.
        let r = j.undo(1, &exec).unwrap();
        assert_eq!(
            r,
            vec![Undone::MovedBack {
                from: b_dst.clone(),
                to: b.clone()
            }]
        );
        assert!(b.exists() && !b_dst.exists() && !root.join("B").exists());

        let r = j.undo(5, &exec).unwrap();
        assert_eq!(r, vec![Undone::Removed(a_dst.clone())]);
        assert!(a.exists() && !root.join("A").exists() && root.exists());

        // Undos persist across reloads.
        drop(j);
        let j = Journal::open(store, false).unwrap();
        assert!(j.entries().is_empty());
    }

    #[test]
    fn undo_hardlink_whose_source_is_gone_moves_it_back() {
        let d = tempfile::tempdir().unwrap();
        let exec = Executor::default();
        let mut j = Journal::in_memory();
        let src = d.path().join("in.mkv");
        let dst = d.path().join("lib/out.mkv");
        fs::write(&src, b"data").unwrap();
        exec.execute(&src, &dst, Action::Hardlink, Conflict::Skip)
            .unwrap();
        let b = j.begin_batch();
        j.record(
            b,
            Action::Hardlink,
            &src,
            &dst,
            &d.path().join("lib"),
            (4, 0),
            false,
        )
        .unwrap();
        fs::remove_file(&src).unwrap(); // the download client cleaned up
        let r = j.undo(1, &exec).unwrap();
        assert!(matches!(r[0], Undone::MovedBack { .. }));
        assert_eq!(fs::read(&src).unwrap(), b"data");
    }
}

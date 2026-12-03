//! Persistent state in an embedded SQLite database (one file, `/config/afrs.db` by default).
//!
//! Everything that must survive a restart lives here:
//! * `journal`: completed operations (undo history, "already processed" check)
//! * `review_item` / `dismissed`: the review queue
//! * `http_cache`: metadata provider responses
//! * `scan_cache`: audiobook-folder verdicts, which need the files' tags to compute
//! * `counter`: id sequences
//!
//! Each table is `(id TEXT PRIMARY KEY, o INTEGER, v TEXT)`: `v` is the serialized struct as
//! JSON and `o` its sort key. The database runs in WAL mode, so other processes (the CLI
//! beside the daemon) can read and write the same file. Every change is a transaction that is
//! committed before `write` returns; with the default `synchronous = NORMAL` a commit survives
//! a crash of afrs, and a power cut can lose only the last few (`AF_DB_SYNC=every` fsyncs every
//! commit). No SQL is written outside this file.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::General;

pub const JOURNAL: &str = "journal";
pub const REVIEW: &str = "review_item";
pub const DISMISSED: &str = "dismissed";
pub const HTTP_CACHE: &str = "http_cache";
pub const SCAN_CACHE: &str = "scan_cache";
const COUNTER: &str = "counter";
const TABLES: [&str; 6] = [JOURNAL, REVIEW, DISMISSED, HTTP_CACHE, SCAN_CACHE, COUNTER];

pub struct Store {
    conn: Mutex<Connection>,
    /// Where the database lives (`None` = in memory).
    path: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("path", &self.path).finish()
    }
}

impl Store {
    /// Open (or create) the database file at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("cannot open database {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // NORMAL (default): in WAL mode commits survive a crash of afrs; a power cut can lose
        // the last few. `AF_DB_SYNC=every`: fsync each commit (FULL), several times slower.
        let full = std::env::var("AF_DB_SYNC").is_ok_and(|v| v.trim() == "every");
        conn.pragma_update(None, "synchronous", if full { "FULL" } else { "NORMAL" })?;
        Self::start(conn, Some(path.to_path_buf()))
    }

    /// A database that lives in memory only (dry runs, tests).
    pub fn memory() -> Result<Self> {
        Self::start(Connection::open_in_memory()?, None)
    }

    fn start(conn: Connection, path: Option<std::path::PathBuf>) -> Result<Self> {
        let mut sql = String::new();
        for t in TABLES {
            sql.push_str(&format!(
                "CREATE TABLE IF NOT EXISTS {t} (id TEXT PRIMARY KEY, o INTEGER NOT NULL, v TEXT NOT NULL) WITHOUT ROWID;\n"
            ));
        }
        conn.execute_batch(&sql)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path,
        })
    }

    /// The database for a config: open (or create) `general.database_path()` and import
    /// legacy files on first use (renaming them only when `writable`; dry runs read them).
    pub fn for_config(g: &General, writable: bool) -> Result<Self> {
        let store = Self::open(&g.database_path())?;
        store.import_legacy(g, writable)?;
        Ok(store)
    }

    /// One-time import of the files older versions used (journal, review queue, metadata
    /// cache) into a fresh database. With `rename`, imported files get an `.imported` suffix.
    pub fn import_legacy(&self, g: &General, rename: bool) -> Result<()> {
        let sources = [&g.journal, &g.review_file, &g.cache_dir];
        if !sources.iter().any(|p| p.exists()) || !self.is_fresh()? {
            return Ok(());
        }
        let done = |p: &Path| {
            if !rename {
                return;
            }
            let mut to = p.as_os_str().to_owned();
            to.push(".imported");
            if let Err(e) = std::fs::rename(p, &to) {
                tracing::warn!("cannot rename {} after import: {e}", p.display());
            }
        };
        if g.journal.is_file() {
            let n = crate::journal::import_legacy(self, &g.journal)?;
            tracing::info!("imported {n} journal entries from {}", g.journal.display());
            done(&g.journal);
        }
        if g.review_file.is_file() {
            let n = crate::review::import_legacy(self, &g.review_file)?;
            tracing::info!("imported {n} review items from {}", g.review_file.display());
            done(&g.review_file);
        }
        if g.cache_dir.is_dir() {
            let n = crate::meta::import_legacy_cache(self, &g.cache_dir)?;
            tracing::info!("imported {n} cached lookups from {}", g.cache_dir.display());
            done(&g.cache_dir);
        }
        Ok(())
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Insert or replace a document. `order` sorts [`all`](Self::all).
    pub fn put<T: Serialize>(&self, table: &str, id: &str, order: i64, v: &T) -> Result<()> {
        self.write(vec![Op::put(table, id, order, v)?])
    }

    /// Apply several changes in order, in one transaction (all or nothing).
    pub fn write(&self, ops: Vec<Op>) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        if let Some(op) = ops.iter().find(|op| !valid_table(op.table())) {
            return Err(anyhow!("invalid table name {:?}", op.table()));
        }
        let mut db = self.db();
        let tx = db.transaction()?;
        for op in &ops {
            match op {
                Op::Put {
                    table,
                    id,
                    order,
                    v,
                } => {
                    tx.prepare_cached(&format!(
                        "INSERT OR REPLACE INTO {table} (id, o, v) VALUES (?1, ?2, ?3)"
                    ))?
                    .execute(params![id, order, v.to_string()])?;
                }
                Op::Delete { table, id } => {
                    tx.prepare_cached(&format!("DELETE FROM {table} WHERE id = ?1"))?
                        .execute(params![id])?;
                }
            }
        }
        tx.commit().context("cannot save to the database")?;
        Ok(())
    }

    /// One document, if present and readable.
    pub fn get<T: DeserializeOwned>(&self, table: &str, id: &str) -> Result<Option<T>> {
        check(table)?;
        let v: Option<String> = self
            .db()
            .prepare_cached(&format!("SELECT v FROM {table} WHERE id = ?1"))?
            .query_row(params![id], |r| r.get(0))
            .optional()?;
        Ok(v.and_then(|v| serde_json::from_str(&v).ok()))
    }

    pub fn delete(&self, table: &str, id: &str) -> Result<()> {
        self.write(vec![Op::delete(table, id)])
    }

    /// Every readable document of a table, ordered by their `order` key.
    pub fn all<T: DeserializeOwned>(&self, table: &str) -> Result<Vec<T>> {
        check(table)?;
        let db = self.db();
        let mut st = db.prepare_cached(&format!("SELECT v FROM {table} ORDER BY o"))?;
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for v in rows {
            match serde_json::from_str(&v?) {
                Ok(t) => out.push(t),
                Err(e) => tracing::warn!("ignoring unreadable {table} record: {e}"),
            }
        }
        Ok(out)
    }

    /// Number of documents in a table.
    pub fn count(&self, table: &str) -> Result<usize> {
        check(table)?;
        let n: i64 = self
            .db()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Remove every document of a table.
    pub fn clear(&self, table: &str) -> Result<()> {
        check(table)?;
        self.db().execute(&format!("DELETE FROM {table}"), [])?;
        Ok(())
    }

    /// Delete the documents of `table` whose `v.t` timestamp is older than `before`.
    pub fn expire(&self, table: &str, before: u64) -> Result<()> {
        check(table)?;
        self.db().execute(
            &format!("DELETE FROM {table} WHERE json_extract(v, '$.t') < ?1"),
            params![before as i64],
        )?;
        Ok(())
    }

    /// Current value of a counter (0 if never set).
    pub fn counter(&self, name: &str) -> Result<u64> {
        Ok(self.get::<u64>(COUNTER, name)?.unwrap_or(0))
    }

    pub fn set_counter(&self, name: &str, value: u64) -> Result<()> {
        self.write(vec![Op::counter(name, value)])
    }

    /// Has anything ever been written (counters exist once the journal or queue was used)?
    pub fn is_fresh(&self) -> Result<bool> {
        let db = self.db();
        for t in [COUNTER, JOURNAL, REVIEW] {
            let any: Option<i64> = db
                .query_row(&format!("SELECT 1 FROM {t} LIMIT 1"), [], |r| r.get(0))
                .optional()?;
            if any.is_some() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Table names are inlined into SQL: only our own tables are allowed.
fn valid_table(t: &str) -> bool {
    TABLES.contains(&t)
}

fn check(table: &str) -> Result<()> {
    if valid_table(table) {
        Ok(())
    } else {
        Err(anyhow!("invalid table name {table:?}"))
    }
}

/// One change for [`Store::write`].
#[derive(Debug)]
pub enum Op {
    Put {
        table: String,
        id: String,
        order: i64,
        v: Value,
    },
    Delete {
        table: String,
        id: String,
    },
}

impl Op {
    fn table(&self) -> &str {
        match self {
            Self::Put { table, .. } | Self::Delete { table, .. } => table,
        }
    }
    pub fn put<T: Serialize>(table: &str, id: &str, order: i64, v: &T) -> Result<Self> {
        Ok(Self::Put {
            table: table.into(),
            id: id.into(),
            order,
            v: serde_json::to_value(v)?,
        })
    }
    pub fn delete(table: &str, id: &str) -> Self {
        Self::Delete {
            table: table.into(),
            id: id.into(),
        }
    }
    /// Set a counter (see [`Store::counter`]).
    pub fn counter(name: &str, value: u64) -> Self {
        Self::Put {
            table: COUNTER.into(),
            id: name.into(),
            order: 0,
            v: value.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
    struct Doc {
        id: u64,
        name: String,
        big: u64,
    }

    #[test]
    fn roundtrip_and_reopen() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("db");
        {
            let s = Store::open(&p).unwrap();
            assert!(s.is_fresh().unwrap());
            let doc = Doc {
                id: 7,
                name: "a/b c:d".into(),
                big: 1_733_000_000_123_456_789,
            };
            s.put("journal", "7", 7, &doc).unwrap();
            s.put("journal", "3", 3, &Doc { id: 3, ..doc }).unwrap();
            s.put("dismissed", "/in/x y.mkv", 0, &"x").unwrap();
            s.set_counter("next", 42).unwrap();
        }
        let s = Store::open(&p).unwrap();
        assert!(!s.is_fresh().unwrap());
        let all: Vec<Doc> = s.all("journal").unwrap();
        assert_eq!(all.iter().map(|d| d.id).collect::<Vec<_>>(), [3, 7]);
        assert_eq!(all[1].big, 1_733_000_000_123_456_789);
        assert_eq!(
            s.get::<String>("dismissed", "/in/x y.mkv").unwrap(),
            Some("x".into())
        );
        assert_eq!(s.get::<String>("dismissed", "/nope").unwrap(), None);
        assert_eq!(s.counter("next").unwrap(), 42);
        s.delete("journal", "3").unwrap();
        assert_eq!(s.count("journal").unwrap(), 1);
        s.clear("journal").unwrap();
        assert_eq!(s.count("journal").unwrap(), 0);
    }

    #[test]
    fn writes_apply_in_order_and_persist() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("db");
        {
            let s = Store::open(&p).unwrap();
            // Changes apply in order: later changes to the same record win.
            s.write(vec![
                Op::put(JOURNAL, "1", 1, &"first").unwrap(),
                Op::put(JOURNAL, "1", 1, &"second").unwrap(),
                Op::put(JOURNAL, "2", 2, &"gone").unwrap(),
                Op::delete(JOURNAL, "2"),
                Op::delete(JOURNAL, "3"),
                Op::put(JOURNAL, "3", 3, &"back").unwrap(),
            ])
            .unwrap();
            assert_eq!(
                s.get::<String>(JOURNAL, "1").unwrap(),
                Some("second".into())
            );
            assert_eq!(s.get::<String>(JOURNAL, "2").unwrap(), None);
            // Many records in one transaction.
            let ops = (10..2010)
                .map(|i| Op::put(HTTP_CACHE, &format!("k{i}"), i, &i).unwrap())
                .collect();
            s.write(ops).unwrap();
            assert!(s.write(vec![Op::delete("bad table;", "x")]).is_err());
        }
        let s = Store::open(&p).unwrap();
        let all: Vec<String> = s.all(JOURNAL).unwrap();
        assert_eq!(all, ["second", "back"]);
        assert_eq!(s.count(HTTP_CACHE).unwrap(), 2000);
        let all: Vec<i64> = s.all(HTTP_CACHE).unwrap();
        assert!(all.windows(2).all(|w| w[0] < w[1]), "sorted by order key");
    }
}

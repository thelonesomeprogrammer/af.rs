//! Persistent state in an embedded SurrealDB database (SurrealKV engine, one folder on disk,
//! `/config/afrs.db` by default).
//!
//! Everything that must survive a restart lives here:
//! * `journal`: completed operations (undo history, "already processed" check)
//! * `review_item` / `dismissed`: the review queue
//! * `http_cache`: metadata provider responses
//! * `scan_cache`: audiobook-folder verdicts, which need the files' tags to compute
//! * `counter`: id sequences
//!
//! The rest of afrs is synchronous, so [`Store`] owns a small tokio runtime and exposes blocking
//! methods. Documents are stored as `{ v: <the serialized struct>, o: <sort key> }`, so the
//! record's own `id` never clashes with a struct field of that name. No SurrealQL is written
//! outside this file.

use std::future::Future;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use surrealdb::Surreal;
use surrealdb::engine::local::{Db, Mem, SurrealKv};

use crate::config::General;

pub const JOURNAL: &str = "journal";
pub const REVIEW: &str = "review_item";
pub const DISMISSED: &str = "dismissed";
pub const HTTP_CACHE: &str = "http_cache";
pub const SCAN_CACHE: &str = "scan_cache";
const COUNTER: &str = "counter";
/// Block cache and memtable size of the database.
const CACHE_BYTES: u64 = 16 * 1024 * 1024;

pub struct Store {
    /// Always `Some` until dropped.
    rt: Option<tokio::runtime::Runtime>,
    db: Surreal<Db>,
    /// Where the database lives (`None` = in memory).
    path: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("path", &self.path).finish()
    }
}

impl Drop for Store {
    /// Shut the datastore down so its folder lock is released now, not at process exit.
    fn drop(&mut self) {
        let db = self.db.clone();
        if let Some(rt) = self.rt.take() {
            if let Err(e) = on(&rt, async move { db.shutdown().await }) {
                tracing::warn!("database shutdown: {e}");
            }
            // Its tasks are done; this also works where a blocking drop is not allowed.
            rt.shutdown_background();
        }
    }
}

impl Store {
    /// Open (or create) the database folder at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let rt = runtime()?;
        let target = path.display().to_string();
        // SurrealKV sizes its caches for a database server (block cache up to half the RAM,
        // memtable up to 1 GiB). afrs keeps a few MB of state: cap both.
        let config = surrealdb::opt::Config::new()
            .datastore_option("surrealkv_block_cache_capacity", CACHE_BYTES)
            .datastore_option("surrealkv_max_memtable_size", CACHE_BYTES);
        let db = on(&rt, async move {
            Surreal::new::<SurrealKv>((target, config)).await
        })
        .map_err(|e| {
            anyhow!(
                "cannot open database {}: {e} (is another afrs process using it?)",
                path.display()
            )
        })?;
        let s = Self {
            rt: Some(rt),
            db,
            path: Some(path.to_path_buf()),
        };
        s.init()?;
        Ok(s)
    }

    /// A database that lives in memory only (dry runs, tests).
    pub fn memory() -> Result<Self> {
        let rt = runtime()?;
        let db = on(&rt, async { Surreal::new::<Mem>(()).await })
            .map_err(|e| anyhow!("cannot create in-memory database: {e}"))?;
        let s = Self {
            rt: Some(rt),
            db,
            path: None,
        };
        s.init()?;
        Ok(s)
    }

    /// The database for a config: open (or create) `general.database_path()` and import
    /// legacy files on first use. Not `writable` (dry runs; the journal and queue then only
    /// read it): when the database is locked by a running daemon, fall back to an in-memory
    /// copy of the legacy files, so a dry run still works beside it.
    pub fn for_config(g: &General, writable: bool) -> Result<Self> {
        let store = match Self::open(&g.database_path()) {
            Ok(s) => s,
            Err(e) if !writable => {
                tracing::warn!("{e:#}; dry run without the saved history and cache");
                Self::memory()?
            }
            Err(e) => return Err(e),
        };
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

    fn init(&self) -> Result<()> {
        let mut sql = String::new();
        for t in [JOURNAL, REVIEW, DISMISSED, HTTP_CACHE, SCAN_CACHE, COUNTER] {
            sql.push_str(&format!("DEFINE TABLE IF NOT EXISTS {t} SCHEMALESS;\n"));
        }
        sql.push_str("DEFINE INDEX IF NOT EXISTS journal_o ON journal FIELDS o;\n");
        self.run(&sql, json!({}))?;
        Ok(())
    }

    /// Run a future on the store's runtime and wait for it.
    fn block<F>(&self, f: F) -> F::Output
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        on(self.rt.as_ref().expect("store is open"), f)
    }

    /// Run SurrealQL and return the rows of its last statement.
    fn run(&self, sql: &str, vars: Value) -> Result<Vec<Value>> {
        let db = self.db.clone();
        // Each query names its namespace: clones of the client do not share a session.
        let sql = format!("USE NS afrs DB afrs;\n{sql}");
        self.block(async move {
            let mut resp = db
                .query(sql)
                .bind(vars)
                .await
                .map_err(|e| anyhow!("database query failed: {e}"))?;
            let errors = resp.take_errors();
            if let Some((_, e)) = errors.into_iter().next() {
                return Err(anyhow!("database query failed: {e}"));
            }
            let n = resp.num_statements();
            if n == 0 {
                return Ok(Vec::new());
            }
            resp.take::<Vec<Value>>(n - 1)
                .map_err(|e| anyhow!("database query failed: {e}"))
        })
    }

    /// Insert or replace a document. `order` sorts [`all`](Self::all).
    pub fn put<T: Serialize>(&self, table: &str, id: &str, order: i64, v: &T) -> Result<()> {
        self.write(vec![Op::put(table, id, order, v)?])
    }

    /// Apply several changes in one round trip and one transaction (all or nothing).
    pub fn write(&self, ops: Vec<Op>) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        let mut sql = String::from("BEGIN TRANSACTION;\n");
        let mut vars = serde_json::Map::new();
        for (i, op) in ops.into_iter().enumerate() {
            match op {
                Op::Put {
                    table,
                    id,
                    order,
                    v,
                } => {
                    sql.push_str(&format!(
                        "UPSERT type::record($t{i}, $i{i}) CONTENT {{ v: $v{i}, o: $o{i} }} RETURN NONE;\n"
                    ));
                    vars.insert(format!("v{i}"), v);
                    vars.insert(format!("o{i}"), order.into());
                    vars.insert(format!("t{i}"), table.into());
                    vars.insert(format!("i{i}"), id.into());
                }
                Op::Delete { table, id } => {
                    sql.push_str(&format!("DELETE type::record($t{i}, $i{i}) RETURN NONE;\n"));
                    vars.insert(format!("t{i}"), table.into());
                    vars.insert(format!("i{i}"), id.into());
                }
            }
        }
        sql.push_str("COMMIT TRANSACTION;");
        self.run(&sql, Value::Object(vars))?;
        Ok(())
    }

    /// One document, if present and readable.
    pub fn get<T: DeserializeOwned>(&self, table: &str, id: &str) -> Result<Option<T>> {
        let rows = self.run(
            "SELECT v FROM ONLY type::record($tb, $id);",
            json!({ "tb": table, "id": id }),
        );
        // `ONLY` on a missing record yields NONE, which may arrive as an empty result.
        let rows = rows?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(None);
        };
        match row.get("v") {
            Some(v) if !v.is_null() => Ok(serde_json::from_value(v.clone()).ok()),
            _ => Ok(None),
        }
    }

    pub fn delete(&self, table: &str, id: &str) -> Result<()> {
        self.write(vec![Op::delete(table, id)])
    }

    /// Every readable document of a table, ordered by their `order` key.
    pub fn all<T: DeserializeOwned>(&self, table: &str) -> Result<Vec<T>> {
        let rows = self.run(
            "SELECT v, o FROM type::table($tb) ORDER BY o;",
            json!({ "tb": table }),
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|mut r| r.get_mut("v").map(Value::take))
            .filter_map(|v| match serde_json::from_value(v) {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::warn!("ignoring unreadable {table} record: {e}");
                    None
                }
            })
            .collect())
    }

    /// Number of documents in a table.
    pub fn count(&self, table: &str) -> Result<usize> {
        let rows = self.run(
            "SELECT count() AS n FROM type::table($tb) GROUP ALL;",
            json!({ "tb": table }),
        )?;
        Ok(rows
            .first()
            .and_then(|r| r.get("n"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize)
    }

    /// Remove every document of a table.
    pub fn clear(&self, table: &str) -> Result<()> {
        self.run(
            "DELETE type::table($tb) RETURN NONE;",
            json!({ "tb": table }),
        )?;
        Ok(())
    }

    /// Delete the documents of `table` whose `v.t` timestamp is older than `before`.
    pub fn expire(&self, table: &str, before: u64) -> Result<()> {
        self.run(
            "DELETE type::table($tb) WHERE v.t < $before RETURN NONE;",
            json!({ "tb": table, "before": before }),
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
        Ok(self.count(COUNTER)? == 0 && self.count(JOURNAL)? == 0 && self.count(REVIEW)? == 0)
    }
}

/// Run `f` as a task on `rt` (whose workers have big stacks: SurrealDB's query engine
/// recurses deeply) and wait for the result on this thread. Never calls `block_on`, so it also
/// works from inside another tokio runtime.
fn on<F>(rt: &tokio::runtime::Runtime, f: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    rt.spawn(async move {
        let _ = tx.send(f.await);
    });
    rx.recv().expect("database task panicked")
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

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        // Access is serialized behind the engine mutex; one worker does it.
        .worker_threads(1)
        .thread_name("afrs-db")
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build()
        .context("cannot start the database runtime")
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
}

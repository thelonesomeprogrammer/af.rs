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
//!
//! **Writes are write-behind.** Every statement costs SurrealDB about a millisecond, but a bulk
//! `INSERT` of many rows costs a few microseconds per row. So [`Store::write`] only queues its
//! changes; a writer thread takes everything queued, coalesces it, and commits it as one
//! transaction (one bulk `INSERT … ON DUPLICATE KEY UPDATE` per table), fsynced like every
//! commit. Placing a file no longer waits for the database. Reads, [`Store::flush`] and drop
//! wait until the queue is committed, so nothing is read stale and a clean stop loses nothing;
//! a crash can lose only the few milliseconds of changes still queued.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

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
/// Rows per bulk `INSERT` / transaction.
const CHUNK: usize = 512;

pub struct Store {
    /// Always `Some` until dropped.
    conn: Option<Arc<Conn>>,
    /// Queue of the writer thread (`None` once dropped).
    tx: Option<mpsc::Sender<Msg>>,
    writer: Option<JoinHandle<()>>,
    /// Where the database lives (`None` = in memory).
    path: Option<std::path::PathBuf>,
}

/// The runtime and client, shared by the store and its writer thread.
struct Conn {
    rt: tokio::runtime::Runtime,
    /// Shared (not cloned): a cloned client would start a session without a namespace.
    db: Arc<Surreal<Db>>,
}

/// A message to the writer thread.
enum Msg {
    Ops(Vec<Op>),
    /// Reply once everything queued before is committed, with the first error since the last
    /// flush, if any.
    Flush(mpsc::SyncSender<Option<String>>),
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("path", &self.path).finish()
    }
}

impl Drop for Store {
    /// Shut the datastore down so its folder lock is released now, not at process exit.
    fn drop(&mut self) {
        // Closing the queue lets the writer commit what is left and stop.
        drop(self.tx.take());
        if let Some(w) = self.writer.take()
            && w.join().is_err()
        {
            tracing::error!("database writer panicked; recent changes may be lost");
        }
        let Some(conn) = self.conn.take() else { return };
        let Ok(conn) = Arc::try_unwrap(conn) else {
            return;
        };
        let db = conn.db.clone();
        if let Err(e) = on(&conn.rt, async move { db.shutdown().await }) {
            tracing::warn!("database shutdown: {e}");
        }
        // Its tasks are done; this also works where a blocking drop is not allowed.
        conn.rt.shutdown_background();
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
            .datastore_option("surrealkv_max_memtable_size", CACHE_BYTES)
            .datastore_option("datastore_sync", sync_mode());
        let db = on(&rt, async move {
            Surreal::new::<SurrealKv>((target, config)).await
        })
        .map_err(|e| {
            anyhow!(
                "cannot open database {}: {e} (is another afrs process using it?)",
                path.display()
            )
        })?;
        Self::start(rt, db, Some(path.to_path_buf()))
    }

    /// A database that lives in memory only (dry runs, tests).
    pub fn memory() -> Result<Self> {
        let rt = runtime()?;
        let db = on(&rt, async { Surreal::new::<Mem>(()).await })
            .map_err(|e| anyhow!("cannot create in-memory database: {e}"))?;
        Self::start(rt, db, None)
    }

    fn start(
        rt: tokio::runtime::Runtime,
        db: Surreal<Db>,
        path: Option<std::path::PathBuf>,
    ) -> Result<Self> {
        let conn = Arc::new(Conn {
            rt,
            db: Arc::new(db),
        });
        conn.init()?;
        let (tx, rx) = mpsc::channel();
        let w = conn.clone();
        let writer = std::thread::Builder::new()
            .name("afrs-db-writer".into())
            .spawn(move || write_loop(&w, &rx))
            .context("cannot start the database writer")?;
        Ok(Self {
            conn: Some(conn),
            tx: Some(tx),
            writer: Some(writer),
            path,
        })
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

    fn conn(&self) -> &Conn {
        self.conn.as_ref().expect("store is open")
    }

    /// Wait until every change queued so far is committed. Returns the first write error
    /// since the last flush (writes are queued, so this is where their errors surface).
    pub fn flush(&self) -> Result<()> {
        let (reply, done) = mpsc::sync_channel(1);
        self.tx
            .as_ref()
            .and_then(|tx| tx.send(Msg::Flush(reply)).ok())
            .ok_or_else(|| anyhow!("the database writer stopped"))?;
        match done.recv() {
            Ok(None) => Ok(()),
            Ok(Some(e)) => Err(anyhow!("{e}")),
            Err(_) => Err(anyhow!("the database writer stopped")),
        }
    }

    /// Run SurrealQL after the queued writes, and return the rows of its last statement.
    fn run(&self, sql: &str, vars: Value) -> Result<Vec<Value>> {
        self.flush()?;
        self.conn().run(sql, vars)
    }

    /// Insert or replace a document. `order` sorts [`all`](Self::all).
    pub fn put<T: Serialize>(&self, table: &str, id: &str, order: i64, v: &T) -> Result<()> {
        self.write(vec![Op::put(table, id, order, v)?])
    }

    /// Queue changes; they are committed together, in order, shortly after (see the module
    /// docs). Changes in one call always land in the same transaction.
    pub fn write(&self, ops: Vec<Op>) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        if let Some(Op::Put { table, .. } | Op::Delete { table, .. }) =
            ops.iter().find(|op| !valid_table(op.table()))
        {
            return Err(anyhow!("invalid table name {table:?}"));
        }
        self.tx
            .as_ref()
            .and_then(|tx| tx.send(Msg::Ops(ops)).ok())
            .ok_or_else(|| anyhow!("the database writer stopped"))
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
        // Sorting here is cheaper than `ORDER BY` in the database.
        let rows = self.run("SELECT v, o FROM type::table($tb);", json!({ "tb": table }))?;
        let mut rows: Vec<(i64, Value)> = rows
            .into_iter()
            .filter_map(|mut r| {
                let o = r.get("o").and_then(Value::as_i64).unwrap_or(0);
                Some((o, r.get_mut("v")?.take()))
            })
            .collect();
        rows.sort_by_key(|(o, _)| *o);
        Ok(rows
            .into_iter()
            .map(|(_, v)| v)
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
        for t in [COUNTER, JOURNAL, REVIEW] {
            let rows = self.run(
                "SELECT VALUE id FROM type::table($tb) LIMIT 1;",
                json!({ "tb": t }),
            )?;
            if !rows.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Conn {
    fn init(&self) -> Result<()> {
        let db = self.db.clone();
        on(
            &self.rt,
            async move { db.use_ns("afrs").use_db("afrs").await },
        )
        .map_err(|e| anyhow!("cannot select the database: {e}"))?;
        let mut sql = String::new();
        for t in [JOURNAL, REVIEW, DISMISSED, HTTP_CACHE, SCAN_CACHE, COUNTER] {
            sql.push_str(&format!("DEFINE TABLE IF NOT EXISTS {t} SCHEMALESS;\n"));
        }
        self.run(&sql, json!({}))?;
        Ok(())
    }

    /// Run SurrealQL and return the rows of its last statement.
    fn run(&self, sql: &str, vars: Value) -> Result<Vec<Value>> {
        let db = self.db.clone();
        let sql = sql.to_owned();
        on(&self.rt, async move {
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

    /// Commit `ops` (in order: later changes to a record win) in transactions of up to
    /// [`CHUNK`] records, as one bulk insert and one delete loop per table.
    fn commit(&self, ops: Vec<Op>) -> Result<()> {
        let mut latest: HashMap<(String, String), Op> = HashMap::with_capacity(ops.len());
        for op in ops {
            latest.insert((op.table().to_owned(), op.id().to_owned()), op);
        }
        let mut ops: Vec<Op> = latest.into_values().collect();
        // Group by table, so each chunk needs few statements.
        ops.sort_by(|a, b| a.table().cmp(b.table()));
        for chunk in ops.chunks(CHUNK) {
            let mut puts: HashMap<&str, Vec<Value>> = HashMap::new();
            let mut dels: HashMap<&str, Vec<&str>> = HashMap::new();
            for op in chunk {
                match op {
                    Op::Put {
                        table,
                        id,
                        order,
                        v,
                    } => puts
                        .entry(table)
                        .or_default()
                        .push(json!({ "id": id, "v": v, "o": order })),
                    Op::Delete { table, id } => dels.entry(table).or_default().push(id),
                }
            }
            let mut sql = String::from("BEGIN TRANSACTION;\n");
            let mut vars = serde_json::Map::new();
            // Table names are checked identifiers (`valid_table`), so they can be inlined.
            for (k, (table, rows)) in puts.into_iter().enumerate() {
                sql.push_str(&format!(
                    "INSERT INTO {table} $p{k} ON DUPLICATE KEY UPDATE v = $input.v, o = $input.o RETURN NONE;\n"
                ));
                vars.insert(format!("p{k}"), Value::Array(rows));
            }
            for (k, (table, ids)) in dels.into_iter().enumerate() {
                sql.push_str(&format!(
                    "FOR $i IN $d{k} {{ DELETE type::record('{table}', $i) RETURN NONE; }};\n"
                ));
                vars.insert(format!("d{k}"), json!(ids));
            }
            sql.push_str("COMMIT TRANSACTION;");
            self.run(&sql, Value::Object(vars))?;
        }
        Ok(())
    }
}

/// Most messages taken from the queue into one commit.
const MAX_BATCH: usize = 4096;

/// The writer thread: commit whatever is queued, as one batch, until the queue closes.
fn write_loop(conn: &Conn, rx: &mpsc::Receiver<Msg>) {
    let mut failed: Option<String> = None;
    while let Ok(first) = rx.recv() {
        let mut ops = Vec::new();
        let mut flushes = Vec::new();
        let mut take = |m: Msg| match m {
            Msg::Ops(o) => ops.extend(o),
            Msg::Flush(r) => flushes.push(r),
        };
        take(first);
        for _ in 1..MAX_BATCH {
            match rx.try_recv() {
                Ok(m) => take(m),
                Err(_) => break,
            }
        }
        if !ops.is_empty()
            && let Err(e) = conn.commit(ops)
        {
            tracing::error!("cannot save to the database: {e:#}");
            failed.get_or_insert_with(|| format!("{e:#}"));
        }
        for r in flushes {
            let _ = r.send(failed.take());
        }
    }
}

/// Table names are inlined into SurrealQL: only plain identifiers are allowed.
fn valid_table(t: &str) -> bool {
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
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

/// When the database flushes to disk: `every` commit, an interval (`1s`), or `never` (leave
/// it to the OS). `AF_DB_SYNC` overrides the default.
fn sync_mode() -> String {
    std::env::var("AF_DB_SYNC")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "every".into())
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
    fn id(&self) -> &str {
        match self {
            Self::Put { id, .. } | Self::Delete { id, .. } => id,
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

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        // Writes go through one writer thread and reads are serialized behind the engine mutex.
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

    #[test]
    fn queued_writes_coalesce_and_are_read_back() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("db");
        {
            let s = Store::open(&p).unwrap();
            // Later changes to the same record win, within one call and across calls.
            s.write(vec![
                Op::put(JOURNAL, "1", 1, &"first").unwrap(),
                Op::put(JOURNAL, "1", 1, &"second").unwrap(),
                Op::put(JOURNAL, "2", 2, &"gone").unwrap(),
                Op::delete(JOURNAL, "2"),
                Op::delete(JOURNAL, "3"),
                Op::put(JOURNAL, "3", 3, &"back").unwrap(),
            ])
            .unwrap();
            // Reads see queued writes.
            assert_eq!(
                s.get::<String>(JOURNAL, "1").unwrap(),
                Some("second".into())
            );
            assert_eq!(s.get::<String>(JOURNAL, "2").unwrap(), None);
            // Many records in one go (more than one transaction chunk).
            let ops = (10..2010)
                .map(|i| Op::put(HTTP_CACHE, &format!("k{i}"), i, &i).unwrap())
                .collect();
            s.write(ops).unwrap();
            assert!(s.write(vec![Op::delete("bad table;", "x")]).is_err());
            // Dropped without a flush: the queue is still committed.
        }
        let s = Store::open(&p).unwrap();
        let all: Vec<String> = s.all(JOURNAL).unwrap();
        assert_eq!(all, ["second", "back"]);
        assert_eq!(s.count(HTTP_CACHE).unwrap(), 2000);
        let all: Vec<i64> = s.all(HTTP_CACHE).unwrap();
        assert!(all.windows(2).all(|w| w[0] < w[1]), "sorted by order key");
        s.flush().unwrap();
    }
}

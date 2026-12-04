//! The processing pipeline: for each file, find its watch, identify it, render the destination,
//! execute the action and record it in the journal.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use regex::Regex;

use crate::action::{Executor, Outcome, SkipReason};
use crate::classify::{FileClass, classify, ext_lower};
use crate::config::{Action, Config, Kind, Uncertain, Watch};
use crate::extras;
use crate::identify::{self, Ident};
use crate::journal::{self, Journal};
use crate::meta::{Lookup, Metadata};
use crate::review::{HeldFile, HoldReason, ReviewItem, ReviewQueue};
use crate::store::Store;
use crate::template::{Template, Vars};

/// Extensions written by download clients while a file is incomplete.
const PARTIAL_EXTS: &[&str] = &[
    "part",
    "partial",
    "!qb",
    "!ut",
    "bc!",
    "crdownload",
    "tmp",
    "aria2",
    "download",
    "dlpart",
];

/// What happened to one source file.
#[derive(Debug, Clone)]
pub struct Event {
    pub src: PathBuf,
    pub result: EventResult,
}

#[derive(Debug, Clone)]
pub enum EventResult {
    Outcome(Outcome),
    Ignored(String),
    /// Waiting for review in the web UI.
    Held(String),
    Error(String),
}

/// Everything that happened during one `run`.
#[derive(Debug, Default)]
pub struct Report {
    pub events: Vec<Event>,
}

impl Report {
    pub fn count(&self, f: impl Fn(&EventResult) -> bool) -> usize {
        self.events.iter().filter(|e| f(&e.result)).count()
    }
    pub fn done(&self) -> usize {
        self.count(|r| matches!(r, EventResult::Outcome(Outcome::Done { .. })))
    }
    pub fn planned(&self) -> usize {
        self.count(|r| matches!(r, EventResult::Outcome(Outcome::Planned { .. })))
    }
    pub fn skipped(&self) -> usize {
        self.count(|r| matches!(r, EventResult::Outcome(Outcome::Skipped { .. })))
    }
    pub fn ignored(&self) -> usize {
        self.count(|r| matches!(r, EventResult::Ignored(_)))
    }
    pub fn held(&self) -> usize {
        self.count(|r| matches!(r, EventResult::Held(_)))
    }
    pub fn errors(&self) -> usize {
        self.count(|r| matches!(r, EventResult::Error(_)))
    }
}

struct WatchRt {
    cfg: Watch,
    input: PathBuf,
    output: PathBuf,
    format: Option<Template>,
    pattern: Option<Regex>,
}

/// Shared between the watcher and the web UI, which use it from several threads at once
/// (everything takes `&self`).
///
/// Locking: the journal and the review queue each have their own mutex, taken only for the
/// in-memory check or the database write and dropped at once. No lock is held while files
/// are read (directory walks, tags, fingerprints) or metadata is looked up online. `placing`
/// serializes the short step "check the journal again, run the action, record it", so two
/// threads never place the same file twice. Order: `placing`, then `journal`, then `review`;
/// `journal` and `review` are never held together.
pub struct Engine {
    pub cfg: Config,
    watches: Vec<WatchRt>,
    exec: Executor,
    journal: Mutex<Journal>,
    review: Mutex<ReviewQueue>,
    placing: Mutex<()>,
    meta: Metadata,
    action_override: Option<Action>,
    /// The database behind the journal, review queue and caches (`None` in some tests).
    pub store: Option<std::sync::Arc<Store>>,
}

impl Engine {
    /// Build an engine from a validated config. `action_override` (`afrs run --action`)
    /// replaces every watch's action; `Some(Action::Test)` opens the journal read-only.
    pub fn new(cfg: Config, action_override: Option<Action>) -> Result<Self> {
        let writable = action_override != Some(Action::Test);
        let store = std::sync::Arc::new(Store::for_config(&cfg.general, writable)?);
        let journal = Journal::open(store.clone(), writable)?;
        let review = ReviewQueue::open(store.clone(), writable)?;
        crate::audiobook::set_scan_store(&store);
        Self::build(cfg, action_override, journal, review, Some(store))
    }

    pub fn with_journal(
        cfg: Config,
        action_override: Option<Action>,
        journal: Journal,
    ) -> Result<Self> {
        Self::with_parts(cfg, action_override, journal, ReviewQueue::in_memory())
    }

    pub fn with_parts(
        cfg: Config,
        action_override: Option<Action>,
        journal: Journal,
        review: ReviewQueue,
    ) -> Result<Self> {
        Self::build(cfg, action_override, journal, review, None)
    }

    fn build(
        cfg: Config,
        action_override: Option<Action>,
        journal: Journal,
        review: ReviewQueue,
        store: Option<std::sync::Arc<Store>>,
    ) -> Result<Self> {
        let mut watches = Vec::new();
        for w in &cfg.watch {
            watches.push(WatchRt {
                input: std::path::absolute(&w.input)?,
                output: std::path::absolute(&w.output)?,
                format: w.format.as_deref().map(Template::parse).transpose()?,
                pattern: w.pattern.as_deref().map(Regex::new).transpose()?,
                cfg: w.clone(),
            });
        }
        let exec = Executor::new(cfg.general.fallback_copy);
        let meta = Metadata::from_config(&cfg, store.clone());
        Ok(Self {
            cfg,
            watches,
            exec,
            journal: Mutex::new(journal),
            review: Mutex::new(review),
            placing: Mutex::new(()),
            meta,
            action_override,
            store,
        })
    }

    pub fn executor(&self) -> &Executor {
        &self.exec
    }

    /// The journal, locked. Hold the guard briefly: processing waits for it.
    pub fn journal(&self) -> MutexGuard<'_, Journal> {
        self.journal.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The review queue, locked. Hold the guard briefly: processing waits for it.
    pub fn review(&self) -> MutexGuard<'_, ReviewQueue> {
        self.review.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn placing(&self) -> MutexGuard<'_, ()> {
        self.placing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Undo one batch of the journal (see [`Journal::undo_batch`]).
    pub fn undo_batch(&self, batch: u64) -> Result<Vec<journal::Undone>> {
        let _placing = self.placing();
        self.journal().undo_batch(batch, &self.exec)
    }

    /// Process every configured input folder once.
    pub fn run_all(&self) -> Report {
        let mut report = Report::default();
        for i in 0..self.watches.len() {
            let input = self.watches[i].input.clone();
            self.process_tree(i, &input, &mut report);
        }
        report
    }

    /// Process specific files or directories. Each path must be inside a configured watch input.
    pub fn run_paths(&self, paths: &[PathBuf]) -> Result<Report> {
        let mut report = Report::default();
        for p in paths {
            let abs = std::path::absolute(p)?;
            let Some(i) = self.watch_for(&abs) else {
                bail!("{} is not inside any configured watch input", p.display());
            };
            self.process_tree(i, &abs, &mut report);
        }
        Ok(report)
    }

    /// Index of the watch whose input contains `path` (the most specific one wins).
    pub fn watch_for(&self, path: &Path) -> Option<usize> {
        self.watches
            .iter()
            .enumerate()
            .filter(|(_, w)| path.starts_with(&w.input))
            .max_by_key(|(_, w)| w.input.components().count())
            .map(|(i, _)| i)
    }

    fn process_tree(&self, widx: usize, path: &Path, report: &mut Report) {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                report.events.push(Event {
                    src: path.into(),
                    result: EventResult::Error(e.to_string()),
                });
                return;
            }
        };
        if meta.is_dir() {
            let w = &self.watches[widx];
            if path != w.input
                && matches!(w.cfg.kind, Kind::Audiobook | Kind::Auto)
                && is_book_dir(
                    path,
                    path.strip_prefix(&w.input).unwrap_or(path),
                    w.cfg.kind,
                )
            {
                self.process_audiobook_dir(widx, path, report);
                return;
            }
            let mut entries: Vec<PathBuf> = match fs::read_dir(path) {
                Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
                Err(e) => {
                    report.events.push(Event {
                        src: path.into(),
                        result: EventResult::Error(e.to_string()),
                    });
                    return;
                }
            };
            entries.sort();
            for e in entries {
                if is_hidden(&e) {
                    continue;
                }
                self.process_tree(widx, &e, report);
            }
        } else if meta.is_file() {
            let mut extra = Vec::new();
            let result = match self.process_file(widx, path, &mut extra) {
                Ok(r) => r,
                Err(e) => EventResult::Error(format!("{e:#}")),
            };
            report.events.push(Event {
                src: path.into(),
                result,
            });
            report.events.extend(extra);
        }
        // Symlinks and special files are ignored on purpose (no loops, no devices).
    }

    /// Hold uncertain units for review instead of guessing?
    fn holds(&self) -> bool {
        self.cfg.general.uncertain(&self.cfg.web) == Uncertain::Hold
    }

    /// The watch's naming format, or the default one for `kind`.
    fn format_for(&self, widx: usize, kind: Kind, vars: &Vars) -> Template {
        self.watches[widx].format.clone().unwrap_or_else(|| {
            Template::parse(identify::default_format(kind, vars)).expect("valid default")
        })
    }

    /// Put a unit into the review queue.
    #[allow(clippy::too_many_arguments)]
    fn hold(
        &self,
        widx: usize,
        unit: &Path,
        files: Vec<HeldFile>,
        book_dir: bool,
        kind: Kind,
        vars: Vars,
        reason: HoldReason,
        proposed: Option<PathBuf>,
    ) -> Result<EventResult> {
        tracing::warn!("{}: held for review: {reason}", unit.display());
        let msg = reason.to_string();
        self.review().add(ReviewItem {
            id: 0,
            ts: 0,
            watch_input: self.watches[widx].input.clone(),
            unit: unit.to_path_buf(),
            files,
            book_dir,
            kind,
            vars,
            reason,
            proposed,
        })?;
        Ok(EventResult::Held(msg))
    }

    /// Check the review queue for a source. `Some` = do not process it now.
    fn review_gate(&self, file: &Path, fp: (u64, u64)) -> Result<Option<EventResult>> {
        let mut review = self.review();
        if review.is_dismissed(file, fp) {
            return Ok(Some(EventResult::Ignored(
                "dismissed in the review UI".into(),
            )));
        }
        review.forget_stale(file, fp)?;
        match review.held(file, fp) {
            // A failed lookup may work now: try again.
            Some(item) if item.reason.retryable() => {
                let id = item.id;
                review.remove(id)?;
                Ok(None)
            }
            Some(item) => Ok(Some(EventResult::Held(item.reason.to_string()))),
            None => Ok(None),
        }
    }

    /// Process a single file; events for sidecars that moved with it go to `extra_events`.
    pub fn process_file(
        &self,
        widx: usize,
        file: &Path,
        extra_events: &mut Vec<Event>,
    ) -> Result<EventResult> {
        if is_partial(file) {
            return Ok(EventResult::Ignored("incomplete download".into()));
        }
        let fp = journal::fingerprint(file)
            .with_context(|| format!("cannot stat {}", file.display()))?;
        if let Some(done) = self.skip_if_processed(file, fp) {
            return Ok(done);
        }
        if let Some(r) = self.review_gate(file, fp)? {
            return Ok(r);
        }
        let hold = self.holds();
        let held_file = || vec![HeldFile::new(file, fp)];

        let w = &self.watches[widx];
        let watch_kind = w.cfg.kind;
        let rel = file.strip_prefix(&w.input).unwrap_or(file);
        let (kind, mut vars) = match identify::identify(watch_kind, file, rel, w.pattern.as_ref()) {
            Ident::Ignored(why) => return Ok(EventResult::Ignored(why)),
            Ident::Unidentified(why) if hold => {
                let kind = identify::fallback_kind(watch_kind, file);
                let vars = identify::base_vars(file);
                let reason = HoldReason::Unidentified(why);
                return self.hold(widx, file, held_file(), false, kind, vars, reason, None);
            }
            Ident::Unidentified(why) => return Ok(EventResult::Ignored(why)),
            Ident::Matched { kind, vars, .. } => (kind, vars),
        };
        let doubt = match self.meta.enrich(kind, &mut vars) {
            Lookup::NoMatch => Some(HoldReason::NoMatch),
            Lookup::Failed(e) => Some(HoldReason::LookupFailed(e)),
            Lookup::Matched | Lookup::NoProvider => None,
        };
        let format = self.format_for(widx, kind, &vars);
        // The file's own metadata fills the whole format: no need to ask the user.
        let doubt = doubt.filter(|_| {
            let complete = identify::tag_vars(kind, file)
                .is_some_and(|t| identify::render_dest(&format, &t, file).is_ok());
            if complete {
                tracing::info!(
                    "{}: no lookup match, placed from its own metadata",
                    file.display()
                );
            }
            !complete
        });
        let output = self.watches[widx].output.clone();
        let dst = identify::render_dest(&format, &vars, file).map(|r| output.join(r));
        if hold {
            if let Some(reason) = doubt {
                let proposed = dst.as_ref().ok().cloned();
                return self.hold(widx, file, held_file(), false, kind, vars, reason, proposed);
            }
            if let Err(e) = &dst {
                let reason = HoldReason::Render(e.to_string());
                return self.hold(widx, file, held_file(), false, kind, vars, reason, None);
            }
        }
        let dst = dst?;
        match self.place_with_extras(widx, file, &dst, fp, kind, extra_events) {
            Err(e) if hold => {
                let reason = HoldReason::Action(format!("{e:#}"));
                self.hold(
                    widx,
                    file,
                    held_file(),
                    false,
                    kind,
                    vars,
                    reason,
                    Some(dst),
                )
            }
            r => r,
        }
    }

    /// Place a main file and let its sidecars follow it (one batch).
    fn place_with_extras(
        &self,
        widx: usize,
        file: &Path,
        dst: &Path,
        fp: (u64, u64),
        kind: Kind,
        extra_events: &mut Vec<Event>,
    ) -> Result<EventResult> {
        // Read the folder before taking the lock.
        let extras: Vec<_> = extras::find(file, kind)
            .into_iter()
            .map(|(src, target)| {
                let fp = journal::fingerprint(&src);
                (src, target, fp)
            })
            .collect();
        let _placing = self.placing();
        // Another thread (the daemon, or the web UI) may have placed it meanwhile.
        if let Some(done) = self.skip_if_processed(file, fp) {
            return Ok(done);
        }
        let mut batch = None;
        let main = self.place(widx, file, dst, fp, &mut batch)?;

        // Sidecars follow the main file to wherever it actually went.
        let placed = match &main {
            EventResult::Outcome(Outcome::Done { dst, .. } | Outcome::Planned { dst, .. }) => {
                Some(dst.clone())
            }
            _ => None,
        };
        if let Some(main_dst) = placed {
            for (src, target, fp) in extras {
                let result = match fp {
                    Some(fp) if self.journal().already_processed(&src, fp).is_none() => self
                        .place(widx, &src, &target.path(&main_dst), fp, &mut batch)
                        .unwrap_or_else(|e| EventResult::Error(format!("{e:#}"))),
                    Some(_) => continue,
                    None => EventResult::Error("cannot stat".into()),
                };
                extra_events.push(Event { src, result });
            }
        }
        Ok(main)
    }

    /// `Skipped(AlreadyProcessed)` if the journal already has this exact source.
    fn skip_if_processed(&self, file: &Path, fp: (u64, u64)) -> Option<EventResult> {
        let journal = self.journal();
        let prev = journal.already_processed(file, fp)?;
        Some(EventResult::Outcome(Outcome::Skipped {
            dst: prev.dst.clone(),
            reason: SkipReason::AlreadyProcessed,
        }))
    }

    /// Put `file` at `dst` with the watch's action and conflict policy, and journal it in
    /// `batch` (a new batch is started on first use). Call with `placing` held.
    fn place(
        &self,
        widx: usize,
        file: &Path,
        dst: &Path,
        fp: (u64, u64),
        batch: &mut Option<u64>,
    ) -> Result<EventResult> {
        let w = &self.watches[widx];
        let action = self
            .action_override
            .unwrap_or_else(|| w.cfg.action(&self.cfg.general));
        let conflict = w.cfg.conflict(&self.cfg.general);
        let root = w.output.clone();

        let outcome = self.exec.execute(file, dst, action, conflict)?;
        if let Outcome::Done {
            action,
            dst,
            replaced,
        } = &outcome
        {
            let mut journal = self.journal();
            let b = *batch.get_or_insert_with(|| journal.begin_batch());
            journal.record(b, *action, file, dst, &root, fp, *replaced)?;
        }
        Ok(EventResult::Outcome(outcome))
    }

    /// A multi-file audiobook: every file in the folder (including disc subfolders, covers and
    /// cue sheets) moves as one unit into the book's library folder, keeping its relative path.
    fn process_audiobook_dir(&self, widx: usize, dir: &Path, report: &mut Report) {
        if let Err(e) = self.try_audiobook_dir(widx, dir, report) {
            report.events.push(Event {
                src: dir.into(),
                result: EventResult::Error(format!("{e:#}")),
            });
        }
    }

    fn try_audiobook_dir(&self, widx: usize, dir: &Path, report: &mut Report) -> Result<()> {
        let mut files = Vec::new();
        collect_files(dir, &mut files);
        files.sort();
        // Stat every file first, then check them all against the journal in one lock.
        let mut stamped = Vec::new();
        for f in files {
            if is_partial(&f) {
                report.events.push(Event {
                    src: f,
                    result: EventResult::Ignored("incomplete download".into()),
                });
                continue;
            }
            match journal::fingerprint(&f) {
                Some(fp) => stamped.push((f, fp)),
                None => report.events.push(Event {
                    src: f,
                    result: EventResult::Error("cannot stat".into()),
                }),
            }
        }
        let mut pending = Vec::new();
        {
            let journal = self.journal();
            for (f, fp) in stamped {
                match journal.already_processed(&f, fp) {
                    Some(prev) => report.events.push(Event {
                        src: f,
                        result: EventResult::Outcome(Outcome::Skipped {
                            dst: prev.dst.clone(),
                            reason: SkipReason::AlreadyProcessed,
                        }),
                    }),
                    None => pending.push((f, fp)),
                }
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        // The folder is one unit: if any of its files is held or dismissed, all of it is.
        for (f, fp) in &pending {
            if let Some(r) = self.review_gate(f, *fp)? {
                report.events.push(Event {
                    src: dir.into(),
                    result: r,
                });
                return Ok(());
            }
        }
        let Some(first_audio) = pending
            .iter()
            .map(|(f, _)| f)
            .find(|f| classify(f) == FileClass::Audio)
            .cloned()
        else {
            return Ok(());
        };

        let hold = self.holds();
        let held: Vec<HeldFile> = pending
            .iter()
            .map(|(f, fp)| HeldFile::new(f, *fp))
            .collect();
        let w = &self.watches[widx];
        let rel_dir = dir.strip_prefix(&w.input).unwrap_or(dir);
        let mut held_event = |r: EventResult| {
            report.events.push(Event {
                src: dir.into(),
                result: r,
            })
        };
        let mut vars = match identify::identify_audiobook_dir(dir, rel_dir, &first_audio) {
            Ident::Matched { vars, .. } => vars,
            Ident::Unidentified(why) if hold => {
                let mut vars = Vars::new();
                if let Some(n) = dir.file_name().and_then(|n| n.to_str()) {
                    vars.insert("original_name".into(), n.into());
                }
                let reason = HoldReason::Unidentified(why);
                let r = self.hold(widx, dir, held, true, Kind::Audiobook, vars, reason, None)?;
                held_event(r);
                return Ok(());
            }
            Ident::Ignored(why) | Ident::Unidentified(why) => {
                held_event(EventResult::Ignored(why));
                return Ok(());
            }
        };
        let doubt = match self.meta.enrich(Kind::Audiobook, &mut vars) {
            Lookup::NoMatch => Some(HoldReason::NoMatch),
            Lookup::Failed(e) => Some(HoldReason::LookupFailed(e)),
            Lookup::Matched | Lookup::NoProvider => None,
        };
        let format = self.format_for(widx, Kind::Audiobook, &vars);
        // The book's own tags fill the whole format: no need to ask the user.
        let doubt = doubt.filter(|_| {
            let complete = identify::dir_tag_vars(dir, &first_audio)
                .is_some_and(|t| format.render_path(&t, None).is_ok());
            if complete {
                tracing::info!(
                    "{}: no lookup match, placed from its own tags",
                    dir.display()
                );
            }
            !complete
        });
        let output = self.watches[widx].output.clone();
        let target = format.render_path(&vars, None).map(|t| output.join(t));
        if hold {
            let reason = match (&target, doubt) {
                (_, Some(r)) => Some(r),
                (Err(e), None) => Some(HoldReason::Render(e.to_string())),
                (Ok(_), None) => None,
            };
            if let Some(reason) = reason {
                let proposed = target.as_ref().ok().cloned();
                let r = self.hold(
                    widx,
                    dir,
                    held,
                    true,
                    Kind::Audiobook,
                    vars,
                    reason,
                    proposed,
                )?;
                held_event(r);
                return Ok(());
            }
        }
        let target = target?;
        let moves: Vec<_> = pending
            .into_iter()
            .map(|(f, fp)| {
                let dst = target.join(f.strip_prefix(dir).unwrap_or(&f));
                (f, fp, dst)
            })
            .collect();
        report.events.extend(self.place_all(widx, &moves));
        Ok(())
    }

    /// Place `(source, fingerprint, destination)` as one batch (an audiobook folder).
    fn place_all(&self, widx: usize, moves: &[(PathBuf, (u64, u64), PathBuf)]) -> Vec<Event> {
        let _placing = self.placing();
        let mut batch = None;
        let mut events = Vec::new();
        for (f, fp, dst) in moves {
            // Another thread may have placed it meanwhile.
            let result = match self.skip_if_processed(f, *fp) {
                Some(done) => done,
                None => self
                    .place(widx, f, dst, *fp, &mut batch)
                    .unwrap_or_else(|e| EventResult::Error(format!("{e:#}"))),
            };
            events.push(Event {
                src: f.clone(),
                result,
            });
        }
        events
    }

    // ----- Review: the web UI's fixes -----

    fn item_watch(&self, item: &ReviewItem) -> Result<usize> {
        self.watches
            .iter()
            .position(|w| w.input == item.watch_input)
            .or_else(|| self.watch_for(&item.unit))
            .with_context(|| {
                format!(
                    "watch folder {} is no longer configured",
                    item.watch_input.display()
                )
            })
    }

    /// Work out where a held item would go with the user's corrections. Touches nothing.
    pub fn preview(&self, id: u64, fix: &Fix) -> Result<Plan> {
        let item = self.review().get(id).cloned();
        self.preview_item(&item.context("no such review item")?, fix)
    }

    fn preview_item(&self, item: &ReviewItem, fix: &Fix) -> Result<Plan> {
        let widx = self.item_watch(item)?;
        let output = &self.watches[widx].output;

        let mut vars = if item.book_dir {
            Vars::new()
        } else {
            identify::base_vars(&item.unit)
        };
        for (k, v) in &fix.vars {
            let (k, v) = (k.trim(), v.trim());
            if !k.is_empty() && !v.is_empty() {
                vars.insert(k.to_string(), v.to_string());
            }
        }
        let lookup = if fix.lookup {
            Some(self.meta.enrich(fix.kind, &mut vars))
        } else {
            None
        };

        let format = match fix
            .format
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
        {
            Some(f) => Some(Template::parse(f).context("invalid format")?),
            None => None,
        };
        let dest = match fix.dest.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            Some(d) => Some(safe_relative(d)?),
            None => None,
        };
        let format = || {
            format
                .clone()
                .or_else(|| self.watches[widx].format.clone())
                .unwrap_or_else(|| {
                    Template::parse(identify::default_format(fix.kind, &vars))
                        .expect("valid default")
                })
        };

        let mut moves = Vec::new();
        if item.book_dir {
            let target = match &dest {
                Some(d) => output.join(d),
                None => output.join(format().render_path(&vars, None)?),
            };
            for f in &item.files {
                let rel = f.path.strip_prefix(&item.unit).unwrap_or(&f.path);
                moves.push((f.path.clone(), target.join(rel)));
            }
        } else {
            let file = &item.unit;
            let dst = match (
                &dest,
                fix.dest.as_deref().is_some_and(|d| d.trim().ends_with('/')),
            ) {
                (Some(d), true) => output.join(d).join(file.file_name().unwrap_or_default()),
                (Some(d), false) => {
                    let mut p = output.join(d);
                    if let Some(ext) = file.extension()
                        && p.extension() != Some(ext)
                    {
                        let mut name = p.file_name().unwrap_or_default().to_os_string();
                        name.push(".");
                        name.push(ext);
                        p.set_file_name(name);
                    }
                    p
                }
                (None, _) => output.join(identify::render_dest(&format(), &vars, file)?),
            };
            for (src, target) in extras::find(file, fix.kind) {
                moves.push((src, target.path(&dst)));
            }
            moves.insert(0, (file.clone(), dst));
        }
        Ok(Plan {
            moves,
            vars,
            lookup,
        })
    }

    /// Place a held item with the user's corrections. The item leaves the queue once its
    /// main file (or every file of a folder) has been placed.
    pub fn apply(&self, id: u64, fix: &Fix) -> Result<Vec<Event>> {
        let item = self.review().get(id).cloned();
        let item = item.context("no such review item")?;
        // May look up metadata online: no lock held.
        let plan = self.preview_item(&item, fix)?;
        self.replace_previous(&item)?;
        let (events, done) = self.place_plan(&item, &plan, fix.kind)?;
        if done {
            self.review().remove(id)?;
        }
        Ok(events)
    }

    /// Carry out a [`Plan`] for `item`. Returns the events and whether everything that
    /// matters was placed.
    fn place_plan(&self, item: &ReviewItem, plan: &Plan, kind: Kind) -> Result<(Vec<Event>, bool)> {
        let widx = self.item_watch(item)?;
        for f in &item.files {
            if journal::fingerprint(&f.path) != Some((f.size, f.mtime_ns)) {
                bail!(
                    "{} changed or disappeared since it was held; use retry",
                    f.path.display()
                );
            }
        }
        let events = if item.book_dir {
            let moves: Vec<_> = item
                .files
                .iter()
                .zip(&plan.moves)
                .map(|(f, (_, dst))| (f.path.clone(), (f.size, f.mtime_ns), dst.clone()))
                .collect();
            self.place_all(widx, &moves)
        } else {
            let f = &item.files[0];
            let mut extra = Vec::new();
            let main = self.place_with_extras(
                widx,
                &f.path,
                &plan.moves[0].1,
                (f.size, f.mtime_ns),
                kind,
                &mut extra,
            )?;
            let mut events = vec![Event {
                src: f.path.clone(),
                result: main,
            }];
            events.extend(extra);
            events
        };
        let main_done = |e: &Event| {
            matches!(
                e.result,
                EventResult::Outcome(Outcome::Done { .. })
                    | EventResult::Outcome(Outcome::Skipped {
                        reason: SkipReason::AlreadyProcessed,
                        ..
                    })
            )
        };
        let done = if item.book_dir {
            events.iter().all(main_done)
        } else {
            main_done(&events[0])
        };
        Ok((events, done))
    }

    // ----- Manual import: any file or folder, with the user's own metadata -----

    /// Build a review item for a file or folder the user wants to import by hand. The path
    /// must be inside a configured watch input. A folder moves as one unit, keeping the
    /// relative paths of its files. The variables are prefilled from the file name and the
    /// embedded tags (no online lookup); `kind` overrides the detected kind.
    pub fn manual_item(&self, path: &Path, kind: Option<Kind>) -> Result<ReviewItem> {
        use std::path::Component;
        let abs = std::path::absolute(path)?;
        if abs.components().any(|c| matches!(c, Component::ParentDir)) {
            bail!("{}: `..` is not allowed", path.display());
        }
        let widx = self.watch_for(&abs).with_context(|| {
            format!("{} is not inside any configured watch input", abs.display())
        })?;
        let w = &self.watches[widx];
        if abs == w.input {
            bail!("pick a file or folder inside the watch input, not the input itself");
        }
        let meta =
            fs::symlink_metadata(&abs).with_context(|| format!("cannot read {}", abs.display()))?;

        let (files, book_dir, mut detected, mut vars) = if meta.is_file() {
            let rel = abs.strip_prefix(&w.input).unwrap_or(&abs);
            let (k, vars) = match identify::identify(w.cfg.kind, &abs, rel, w.pattern.as_ref()) {
                Ident::Matched { kind, vars, .. } => (kind, vars),
                Ident::Ignored(_) | Ident::Unidentified(_) => (
                    identify::fallback_kind(w.cfg.kind, &abs),
                    identify::base_vars(&abs),
                ),
            };
            (vec![abs.clone()], false, k, vars)
        } else if meta.is_dir() {
            let mut files = Vec::new();
            collect_files(&abs, &mut files);
            files.retain(|f| !is_partial(f));
            files.sort();
            let rel = abs.strip_prefix(&w.input).unwrap_or(&abs);
            let audio = files
                .iter()
                .find(|f| classify(f) == FileClass::Audio)
                .cloned();
            let (k, vars) = match audio.map(|a| identify::identify_audiobook_dir(&abs, rel, &a)) {
                Some(Ident::Matched { vars, .. }) => (Kind::Audiobook, vars),
                Some(_) => (Kind::Audiobook, Vars::new()),
                None => (identify::fallback_kind(w.cfg.kind, &abs), Vars::new()),
            };
            (files, true, k, vars)
        } else {
            bail!("{} is not a regular file or folder", abs.display());
        };
        if book_dir && let Some(n) = abs.file_name().and_then(|n| n.to_str()) {
            vars.entry("original_name".into())
                .or_insert_with(|| n.into());
        }
        if detected == Kind::Auto {
            detected = Kind::Generic;
        }

        let mut stamped = Vec::new();
        for f in files {
            let fp =
                journal::fingerprint(&f).with_context(|| format!("cannot stat {}", f.display()))?;
            stamped.push((f, fp));
        }
        // Files placed before are kept: applying the item replaces their earlier placement
        // (see `replace_previous`).
        let held: Vec<HeldFile> = stamped
            .iter()
            .map(|(f, fp)| HeldFile::new(f, *fp))
            .collect();
        if held.is_empty() {
            bail!("{} holds no files", abs.display());
        }
        Ok(ReviewItem {
            id: 0,
            ts: 0,
            watch_input: w.input.clone(),
            unit: abs,
            files: held,
            book_dir,
            kind: kind.filter(|k| *k != Kind::Auto).unwrap_or(detected),
            vars,
            reason: HoldReason::Manual,
            proposed: None,
        })
    }

    /// Add a file or folder to the review queue so the user can fill in its metadata in the
    /// web UI. While it waits there, automatic processing leaves it alone.
    pub fn add_manual(&self, path: &Path, kind: Option<Kind>) -> Result<u64> {
        let item = self.manual_item(path, kind)?;
        tracing::info!("{}: added for manual import", item.unit.display());
        self.review().add(item)
    }

    /// Import a file or folder in one step with the user's own metadata (`afrs import`).
    /// The prefilled variables are not used: pass every variable the format needs in `fix`.
    pub fn import(&self, path: &Path, fix: &Fix) -> Result<(Plan, Vec<Event>)> {
        let item = self.manual_item(path, Some(fix.kind))?;
        let plan = self.preview_item(&item, fix)?;
        self.replace_previous(&item)?;
        let (events, done) = self.place_plan(&item, &plan, fix.kind)?;
        if done {
            // It may have been waiting in the review queue.
            self.review().release(&item.files)?;
        }
        Ok((plan, events))
    }

    /// Journal batches that placed any of the item's files as they are now (same path, size
    /// and mtime, destination still there), oldest first.
    pub fn previous_batches(&self, item: &ReviewItem) -> Vec<u64> {
        let journal = self.journal();
        let mut batches: Vec<u64> = item
            .files
            .iter()
            .filter_map(|f| journal.already_processed(&f.path, (f.size, f.mtime_ns)))
            .map(|e| e.batch)
            .collect();
        batches.sort_unstable();
        batches.dedup();
        batches
    }

    /// Where the item's files were placed before (empty if never).
    pub fn previous_placements(&self, item: &ReviewItem) -> Vec<PathBuf> {
        let journal = self.journal();
        item.files
            .iter()
            .filter_map(|f| journal.already_processed(&f.path, (f.size, f.mtime_ns)))
            .map(|e| e.dst.clone())
            .collect()
    }

    /// Does `path` (a file, or a folder at any depth) hold a file that was never placed, or
    /// whose placement is gone? Partial downloads and hidden files do not count. Stops at the
    /// first one.
    pub fn holds_unplaced(&self, path: &Path) -> bool {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if meta.is_file() {
            if is_hidden(path) || is_partial(path) {
                return false;
            }
            return journal::fingerprint(path)
                .is_none_or(|fp| self.journal().already_processed(path, fp).is_none());
        }
        if !meta.is_dir() {
            return false;
        }
        let Ok(rd) = fs::read_dir(path) else {
            return false;
        };
        rd.flatten()
            .filter(|e| !is_hidden(&e.path()))
            .any(|e| self.holds_unplaced(&e.path()))
    }

    /// Re-import: undo the earlier placement of a hand-added item's files (whole batches,
    /// like `afrs undo`, so their sidecars go too) before it is placed again.
    fn replace_previous(&self, item: &ReviewItem) -> Result<()> {
        if item.reason != HoldReason::Manual {
            return Ok(());
        }
        for batch in self.previous_batches(item) {
            let undone = self.undo_batch(batch)?;
            tracing::info!(
                "{}: undid {} earlier operation(s) to import it again",
                item.unit.display(),
                undone.len()
            );
        }
        Ok(())
    }

    /// Forget a held item and run automatic identification on it again.
    pub fn retry(&self, id: u64) -> Result<Report> {
        let item = self.review().remove(id)?.context("no such review item")?;
        if fs::symlink_metadata(&item.unit).is_err() {
            return Ok(Report::default());
        }
        self.run_paths(std::slice::from_ref(&item.unit))
    }

    /// Leave a held item's files alone for good (until they change). An item added by hand
    /// is simply removed, and its files go back to automatic processing.
    pub fn dismiss(&self, id: u64) -> Result<()> {
        let mut review = self.review();
        let item = review.get(id).context("no such review item")?;
        if item.reason == HoldReason::Manual {
            review.remove(id)?;
        } else {
            review.dismiss(id)?;
        }
        Ok(())
    }

    /// The watches as `(input, output, kind)`.
    pub fn watch_folders(&self) -> impl Iterator<Item = (&Path, &Path, Kind)> {
        self.watches
            .iter()
            .map(|w| (w.input.as_path(), w.output.as_path(), w.cfg.kind))
    }

    /// Output folder of the watch a review item belongs to.
    pub fn item_output(&self, item: &ReviewItem) -> Option<&Path> {
        self.item_watch(item)
            .ok()
            .map(|i| self.watches[i].output.as_path())
    }
}

/// The user's corrections for a held item, or the metadata of a manual import.
#[derive(Debug, Clone, Default)]
pub struct Fix {
    pub kind: Kind,
    /// Variables; empty keys or values are dropped.
    pub vars: Vec<(String, String)>,
    /// Naming format for this item only (default: the watch's).
    pub format: Option<String>,
    /// Destination relative to the watch output; overrides the format. A trailing `/` keeps
    /// the file name.
    pub dest: Option<String>,
    /// Look up online metadata with the corrected variables.
    pub lookup: bool,
}

/// What [`Engine::preview`] worked out.
#[derive(Debug, Clone)]
pub struct Plan {
    /// `(source, destination)`, main file first.
    pub moves: Vec<(PathBuf, PathBuf)>,
    /// The final variables.
    pub vars: Vars,
    /// Result of the metadata lookup, if one was asked for.
    pub lookup: Option<Lookup>,
}

/// A user-supplied path relative to a library root: no root, no `..`.
fn safe_relative(s: &str) -> Result<PathBuf> {
    use std::path::Component;
    let p = Path::new(s);
    if !p
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        bail!("destination must be relative to the library folder, without `..`");
    }
    Ok(p.components().collect())
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if is_hidden(&p) {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() => collect_files(&p, out),
            Ok(t) if t.is_file() => out.push(p),
            _ => {}
        }
    }
}

/// Single-file audiobook formats; several of them in one folder are separate books.
fn is_single_file_book(p: &Path) -> bool {
    matches!(ext_lower(p).as_deref(), Some("m4b" | "aax" | "aaxc"))
}

fn is_disc_dir(p: &Path) -> bool {
    use std::sync::LazyLock;
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(cd|disc|disk|part)\s*\d+$").unwrap());
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| RE.is_match(n))
}

/// Audio files directly in `dir`, its disc folders (`CD1`, `Disc 2`) and how many other
/// folders it has.
fn scan_book_dir(dir: &Path) -> Option<(Vec<PathBuf>, Vec<PathBuf>, usize)> {
    let rd = fs::read_dir(dir).ok()?;
    let (mut audio, mut discs, mut others) = (Vec::new(), Vec::new(), 0);
    for e in rd.flatten() {
        let p = e.path();
        if is_hidden(&p) || is_partial(&p) {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() && is_disc_dir(&p) => discs.push(p),
            Ok(t) if t.is_dir() => others += 1,
            Ok(t) if t.is_file() && classify(&p) == FileClass::Audio => audio.push(p),
            _ => {}
        }
    }
    audio.sort();
    discs.sort();
    Some((audio, discs, others))
}

/// Is `dir` (at `rel` inside the watch input) one multi-file audiobook? True when it directly
/// holds audio chapters, or only disc folders (`CD1`, `Disc 2`) that do. Several `.m4b` files
/// side by side are separate books. For `kind = "auto"`, other audio (mp3, ...) must also
/// look like an audiobook rather than music (see [`crate::audiobook`]).
fn is_book_dir(dir: &Path, rel: &Path, kind: Kind) -> bool {
    let Some((mut audio, discs, others)) = scan_book_dir(dir) else {
        return false;
    };
    if audio.is_empty() {
        if others > 0 || discs.is_empty() {
            return false;
        }
        for d in &discs {
            if let Some((a, _, _)) = scan_book_dir(d) {
                audio.extend(a);
            }
        }
    } else if audio.len() >= 2
        && audio.iter().all(|p| is_single_file_book(p))
        && !parts_of_one_book(&audio)
    {
        return false;
    }
    if audio.is_empty() {
        return false;
    }
    if kind == Kind::Auto && !audio.iter().any(|p| is_single_file_book(p)) {
        return crate::audiobook::looks_like_audiobook(rel, &audio);
    }
    true
}

/// Are these `.m4b` files numbered parts of one book rather than separate books? The album
/// tags of the first and last file decide when both have one (same book or not). Otherwise
/// the names do: they differ only in numbering (`001 - Oathbringer.m4b`,
/// `002 - Oathbringer.m4b`, or just `01.m4b`, `02.m4b`), or most are chapter files.
fn parts_of_one_book(audio: &[PathBuf]) -> bool {
    let album = |p: &Path| {
        crate::meta::embedded::audio_info(p)
            .ok()
            .and_then(|i| i.meta.title)
            .map(|t| crate::meta::norm(&t))
            .filter(|t| !t.is_empty())
    };
    if let (Some(a), Some(b)) = (audio.first(), audio.last())
        && let (Some(a), Some(b)) = (album(a), album(b))
    {
        return a == b;
    }
    let stems: Vec<&str> = audio
        .iter()
        .filter_map(|p| p.file_stem()?.to_str())
        .collect();
    let mut bases = stems.iter().map(|s| unnumbered(s));
    let first = bases.next();
    if first.is_some() && bases.all(|b| Some(&b) == first.as_ref()) {
        return true;
    }
    let chapters = stems
        .iter()
        .filter(|s| crate::audiobook::chapter_name(s))
        .count();
    chapters * 2 >= stems.len()
}

/// A file stem without its numbering: `001 - Oathbringer`, `Oathbringer Part 2` and
/// `Oathbringer (03)` all become `oathbringer`.
fn unnumbered(stem: &str) -> String {
    use std::sync::LazyLock;
    static NUM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:part|pt|track|chapter|ch|disc|disk|cd|file)?[\s._-]*\d+(?:\s*of\s*\d+)?\b",
        )
        .unwrap()
    });
    crate::meta::norm(&NUM.replace_all(stem, " "))
}

fn is_hidden(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'))
}

/// Is `p` an incomplete download (`.part`, `.!qB`, ...)?
pub fn is_partial(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PARTIAL_EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

#[cfg(test)]
mod book_dir_tests {
    use super::*;

    fn dir_with(names: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for n in names {
            fs::write(d.path().join(n), b"").unwrap();
        }
        d
    }

    #[test]
    fn numbered_m4b_parts_are_one_book() {
        let d = dir_with(&[
            "001 - Oathbringer.m4b",
            "002 - Oathbringer.m4b",
            "140 - Oathbringer.m4b",
            "Oathbringer.cue",
            "Oathbringer.jpg",
        ]);
        let rel = Path::new("Brandon Sanderson - Oathbringer.M4B");
        assert!(is_book_dir(d.path(), rel, Kind::Auto));
        assert!(is_book_dir(d.path(), rel, Kind::Audiobook));
        let d = dir_with(&["01.m4b", "02.m4b"]);
        assert!(is_book_dir(d.path(), Path::new("Book"), Kind::Auto));
        let d = dir_with(&["Chapter 1.m4b", "Chapter 2 - Into the Storm.m4b"]);
        assert!(is_book_dir(d.path(), Path::new("Book"), Kind::Auto));
    }

    #[test]
    fn different_m4b_books_stay_separate() {
        let d = dir_with(&["Mistborn.m4b", "The Well of Ascension.m4b"]);
        assert!(!is_book_dir(
            d.path(),
            Path::new("Brandon Sanderson"),
            Kind::Auto
        ));
        let d = dir_with(&[
            "Book 1 - Mistborn.m4b",
            "Book 2 - The Well of Ascension.m4b",
        ]);
        assert!(!is_book_dir(
            d.path(),
            Path::new("Brandon Sanderson"),
            Kind::Audiobook
        ));
    }

    #[test]
    fn numbering_is_removed() {
        assert_eq!(unnumbered("001 - Oathbringer"), "oathbringer");
        assert_eq!(unnumbered("Oathbringer Part 2 of 5"), "oathbringer");
        assert_eq!(unnumbered("Oathbringer (03)"), "oathbringer");
        assert_eq!(unnumbered("07"), "");
        assert_ne!(
            unnumbered("Book 1 - Mistborn"),
            unnumbered("Book 2 - Hero of Ages")
        );
    }
}

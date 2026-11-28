//! The processing pipeline: for each file, find its watch, identify it, render the destination,
//! execute the action and record it in the journal.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use regex::Regex;

use crate::action::{Executor, Outcome, SkipReason};
use crate::classify::{FileClass, classify, ext_lower};
use crate::config::{Action, Config, Kind, Watch};
use crate::extras;
use crate::identify::{self, Ident};
use crate::journal::{self, Journal};
use crate::meta::Metadata;
use crate::template::Template;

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

pub struct Engine {
    pub cfg: Config,
    watches: Vec<WatchRt>,
    exec: Executor,
    pub journal: Journal,
    meta: Metadata,
    action_override: Option<Action>,
}

impl Engine {
    /// Build an engine from a validated config. `action_override` (`afrs run --action`)
    /// replaces every watch's action; `Some(Action::Test)` opens the journal read-only.
    pub fn new(cfg: Config, action_override: Option<Action>) -> Result<Self> {
        let journal = Journal::open(&cfg.general.journal, action_override != Some(Action::Test))?;
        Self::with_journal(cfg, action_override, journal)
    }

    pub fn with_journal(
        cfg: Config,
        action_override: Option<Action>,
        journal: Journal,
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
        let meta = Metadata::from_config(&cfg);
        Ok(Self {
            cfg,
            watches,
            exec,
            journal,
            meta,
            action_override,
        })
    }

    pub fn executor(&self) -> &Executor {
        &self.exec
    }

    /// Process every configured input folder once.
    pub fn run_all(&mut self) -> Report {
        let mut report = Report::default();
        for i in 0..self.watches.len() {
            let input = self.watches[i].input.clone();
            self.process_tree(i, &input, &mut report);
        }
        report
    }

    /// Process specific files or directories. Each path must be inside a configured watch input.
    pub fn run_paths(&mut self, paths: &[PathBuf]) -> Result<Report> {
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

    fn process_tree(&mut self, widx: usize, path: &Path, report: &mut Report) {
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
                && is_book_dir(path, w.cfg.kind)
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

    /// Process a single file; events for sidecars that moved with it go to `extra_events`.
    pub fn process_file(
        &mut self,
        widx: usize,
        file: &Path,
        extra_events: &mut Vec<Event>,
    ) -> Result<EventResult> {
        if is_partial(file) {
            return Ok(EventResult::Ignored("incomplete download".into()));
        }
        let fp = journal::fingerprint(file)
            .with_context(|| format!("cannot stat {}", file.display()))?;
        if let Some(prev) = self.journal.already_processed(file, fp) {
            return Ok(EventResult::Outcome(Outcome::Skipped {
                dst: prev.dst.clone(),
                reason: SkipReason::AlreadyProcessed,
            }));
        }

        let w = &self.watches[widx];
        let rel = file.strip_prefix(&w.input).unwrap_or(file);
        let ident = match identify::identify(w.cfg.kind, file, rel, w.pattern.as_ref()) {
            Ident::Ignored(why) => return Ok(EventResult::Ignored(why)),
            Ident::Matched {
                kind,
                mut vars,
                default_format,
            } => {
                self.meta.enrich(kind, &mut vars);
                Ident::Matched {
                    kind,
                    vars,
                    default_format,
                }
            }
        };
        let kind = match &ident {
            Ident::Matched { kind, .. } => *kind,
            Ident::Ignored(_) => unreachable!(),
        };
        let rel = identify::destination(&ident, w.format.as_ref(), file).expect("matched")?;
        let dst = w.output.join(rel);
        let mut batch = None;
        let main = self.place(widx, file, &dst, fp, &mut batch)?;

        // Sidecars follow the main file to wherever it actually went.
        let placed = match &main {
            EventResult::Outcome(Outcome::Done { dst, .. } | Outcome::Planned { dst, .. }) => {
                Some(dst.clone())
            }
            _ => None,
        };
        if let Some(main_dst) = placed {
            for (src, target) in extras::find(file, kind) {
                let result = match journal::fingerprint(&src) {
                    Some(fp) if self.journal.already_processed(&src, fp).is_none() => self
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

    /// Put `file` at `dst` with the watch's action and conflict policy, and journal it in
    /// `batch` (a new batch is started on first use).
    fn place(
        &mut self,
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
            let b = *batch.get_or_insert_with(|| self.journal.begin_batch());
            self.journal
                .record(b, *action, file, dst, &root, fp, *replaced)?;
        }
        Ok(EventResult::Outcome(outcome))
    }

    /// A multi-file audiobook: every file in the folder (including disc subfolders, covers and
    /// cue sheets) moves as one unit into the book's library folder, keeping its relative path.
    fn process_audiobook_dir(&mut self, widx: usize, dir: &Path, report: &mut Report) {
        let mut files = Vec::new();
        collect_files(dir, &mut files);
        files.sort();
        let mut pending = Vec::new();
        for f in files {
            if is_partial(&f) {
                report.events.push(Event {
                    src: f,
                    result: EventResult::Ignored("incomplete download".into()),
                });
                continue;
            }
            match journal::fingerprint(&f) {
                Some(fp) => match self.journal.already_processed(&f, fp) {
                    Some(prev) => report.events.push(Event {
                        src: f.clone(),
                        result: EventResult::Outcome(Outcome::Skipped {
                            dst: prev.dst.clone(),
                            reason: SkipReason::AlreadyProcessed,
                        }),
                    }),
                    None => pending.push((f, fp)),
                },
                None => report.events.push(Event {
                    src: f,
                    result: EventResult::Error("cannot stat".into()),
                }),
            }
        }
        if pending.is_empty() {
            return;
        }
        let Some(first_audio) = pending
            .iter()
            .map(|(f, _)| f)
            .find(|f| classify(f) == FileClass::Audio)
            .cloned()
        else {
            return;
        };

        let w = &self.watches[widx];
        let rel_dir = dir.strip_prefix(&w.input).unwrap_or(dir);
        let (vars, default_format) =
            match identify::identify_audiobook_dir(dir, rel_dir, &first_audio) {
                Ident::Matched {
                    mut vars,
                    default_format,
                    ..
                } => {
                    self.meta.enrich(Kind::Audiobook, &mut vars);
                    (vars, default_format)
                }
                Ident::Ignored(why) => {
                    report.events.push(Event {
                        src: dir.into(),
                        result: EventResult::Ignored(why),
                    });
                    return;
                }
            };
        let target = match &w.format {
            Some(t) => t.render_path(&vars, None),
            None => Template::parse(default_format)
                .expect("valid default")
                .render_path(&vars, None),
        };
        let target = match target {
            Ok(t) => w.output.join(t),
            Err(e) => {
                report.events.push(Event {
                    src: dir.into(),
                    result: EventResult::Error(e.to_string()),
                });
                return;
            }
        };
        let mut batch = None;
        for (f, fp) in pending {
            let dst = target.join(f.strip_prefix(dir).unwrap_or(&f));
            let result = self
                .place(widx, &f, &dst, fp, &mut batch)
                .unwrap_or_else(|e| EventResult::Error(format!("{e:#}")));
            report.events.push(Event { src: f, result });
        }
    }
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

/// Is `dir` one multi-file audiobook? True when it directly holds audio chapters (for
/// `kind = "auto"` only m4b/aax files count), or only disc folders (`CD1`, `Disc 2`) that do.
fn is_book_dir(dir: &Path, kind: Kind) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    let (mut audio, mut single, mut discs, mut others) = (0, 0, Vec::new(), 0);
    for e in rd.flatten() {
        let p = e.path();
        if is_hidden(&p) {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() && is_disc_dir(&p) => discs.push(p),
            Ok(t) if t.is_dir() => others += 1,
            Ok(t) if t.is_file() && classify(&p) == FileClass::Audio => {
                if kind == Kind::Auto && !is_single_file_book(&p) {
                    continue;
                }
                audio += 1;
                if is_single_file_book(&p) {
                    single += 1;
                }
            }
            _ => {}
        }
    }
    if audio > 0 {
        // Several .m4b files side by side are usually separate books.
        return !(audio >= 2 && single == audio);
    }
    others == 0 && !discs.is_empty() && discs.iter().any(|d| is_book_dir(d, kind))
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

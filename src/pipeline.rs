//! The processing pipeline: for each file, find its watch, identify it, render the destination,
//! execute the action and record it in the journal.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use regex::Regex;

use crate::action::{Executor, Outcome, SkipReason};
use crate::config::{Action, Config, Kind, Watch};
use crate::journal::{self, Journal};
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

/// Result of identifying one file.
#[derive(Debug, Clone)]
pub enum Ident {
    /// Rename the file using these variables and the watch's (or the default) format.
    Matched {
        kind: Kind,
        vars: Vars,
        default_format: &'static str,
    },
    /// Leave the file alone.
    Ignored(String),
}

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
        Ok(Self {
            cfg,
            watches,
            exec,
            journal,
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
            let result = match self.process_file(widx, path) {
                Ok(r) => r,
                Err(e) => EventResult::Error(format!("{e:#}")),
            };
            report.events.push(Event {
                src: path.into(),
                result,
            });
        }
        // Symlinks and special files are ignored on purpose (no loops, no devices).
    }

    /// Process a single file.
    pub fn process_file(&mut self, widx: usize, file: &Path) -> Result<EventResult> {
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
        let (vars, default_format) = match identify(w, file) {
            Ident::Matched {
                vars,
                default_format,
                ..
            } => (vars, default_format),
            Ident::Ignored(why) => return Ok(EventResult::Ignored(why)),
        };
        let parsed_default;
        let template = match &w.format {
            Some(t) => t,
            None => {
                parsed_default = Template::parse(default_format)?;
                &parsed_default
            }
        };
        let rel = if template.is_dir_format() {
            template
                .render_path(&vars, None)?
                .join(file.file_name().unwrap_or_default())
        } else {
            template.render_path(&vars, vars.get("ext").map(String::as_str))?
        };
        let dst = w.output.join(rel);
        let action = self
            .action_override
            .unwrap_or_else(|| w.cfg.action(&self.cfg.general));
        let conflict = w.cfg.conflict(&self.cfg.general);
        let root = w.output.clone();

        let outcome = self.exec.execute(file, &dst, action, conflict)?;
        if let Outcome::Done {
            action,
            dst,
            replaced,
        } = &outcome
        {
            let batch = self.journal.begin_batch();
            self.journal
                .record(batch, *action, file, dst, &root, fp, *replaced)?;
        }
        Ok(EventResult::Outcome(outcome))
    }
}

fn is_hidden(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'))
}

fn is_partial(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PARTIAL_EXTS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Base variables every kind gets: `original_name` (file stem), `ext` and `parent`.
pub fn base_vars(file: &Path) -> Vars {
    let mut v = Vars::new();
    if let Some(s) = file.file_stem().and_then(|s| s.to_str()) {
        v.insert("original_name".into(), s.into());
    }
    if let Some(e) = file.extension().and_then(|s| s.to_str()) {
        v.insert("ext".into(), e.into());
    }
    if let Some(p) = file
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
    {
        v.insert("parent".into(), p.into());
    }
    v
}

fn identify(w: &WatchRt, file: &Path) -> Ident {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let mut vars = base_vars(file);
    if let Some(re) = &w.pattern {
        let Some(caps) = re.captures(name) else {
            return Ident::Ignored("does not match the watch's `match` pattern".into());
        };
        for (i, c) in caps.iter().enumerate().skip(1) {
            if let Some(c) = c {
                vars.insert(i.to_string(), c.as_str().to_string());
            }
        }
        for n in re.capture_names().flatten() {
            if let Some(c) = caps.name(n) {
                vars.insert(n.to_string(), c.as_str().to_string());
            }
        }
    }
    match w.cfg.kind {
        Kind::Generic => Ident::Matched {
            kind: Kind::Generic,
            vars,
            default_format: "{original_name}",
        },
        other => Ident::Ignored(format!("kind `{other}` is not supported yet")),
    }
}

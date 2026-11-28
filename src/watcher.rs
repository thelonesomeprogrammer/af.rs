//! The watch daemon: inotify events plus an optional periodic rescan.
//!
//! The unit of work is one top-level entry of a watch input, that is one download (a single
//! file or a release folder). A unit is processed when it has settled: its file count, total
//! size and newest mtime did not change for `settle_secs`, and it holds no partial-download
//! files. Season packs, audiobook folders and sidecars are therefore handled whole, and
//! nothing is touched while a download client is still writing. Files that were already
//! handled are skipped through the journal, so rescans are cheap and idempotent.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use notify::{EventKind, RecursiveMode, Watcher as _};

use crate::action::Outcome;
use crate::pipeline::{Engine, EventResult, Report, is_partial};

/// Size, count and mtime summary of a unit, used to decide whether it is still changing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct UnitState {
    files: u64,
    bytes: u64,
    newest_mtime_ns: u64,
    partial: bool,
}

fn unit_state(path: &Path) -> Option<UnitState> {
    fn walk(p: &Path, s: &mut UnitState) {
        let Ok(m) = fs::symlink_metadata(p) else {
            return;
        };
        if m.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    walk(&e.path(), s);
                }
            }
        } else if m.is_file() {
            s.files += 1;
            s.bytes += m.len();
            if let Some((_, mt)) = crate::journal::fingerprint(p) {
                s.newest_mtime_ns = s.newest_mtime_ns.max(mt);
            }
            s.partial |= is_partial(p);
        }
    }
    fs::symlink_metadata(path).ok()?;
    let mut s = UnitState::default();
    walk(path, &mut s);
    Some(s)
}

/// How often pending units are checked.
const TICK: Duration = Duration::from_millis(250);

struct Pending {
    state: Option<UnitState>,
    since: Instant,
}

pub struct Daemon {
    /// Shared with the web UI, which takes the lock to apply fixes.
    engine: Arc<Mutex<Engine>>,
    inputs: Vec<PathBuf>,
    settle: Duration,
    scan_every: Option<Duration>,
    use_inotify: bool,
    pending: HashMap<PathBuf, Pending>,
    stop: Arc<AtomicBool>,
}

impl Daemon {
    pub fn new(engine: Arc<Mutex<Engine>>, stop: Arc<AtomicBool>) -> Result<Self> {
        let guard = engine.lock().unwrap_or_else(|e| e.into_inner());
        let g = &guard.cfg.general;
        let settle = Duration::from_secs(g.settle_secs);
        let scan_every =
            (g.scan_interval_secs > 0).then(|| Duration::from_secs(g.scan_interval_secs));
        let use_inotify = g.inotify;
        let inputs = guard
            .cfg
            .watch
            .iter()
            .map(|w| std::path::absolute(&w.input))
            .collect::<std::io::Result<Vec<_>>>()?;
        drop(guard);
        Ok(Self {
            engine,
            inputs,
            settle,
            scan_every,
            use_inotify,
            pending: HashMap::new(),
            stop,
        })
    }

    /// The top-level entry of a watch input that contains `path`.
    fn unit_of(&self, path: &Path) -> Option<PathBuf> {
        let input = self
            .inputs
            .iter()
            .filter(|i| path.starts_with(i))
            .max_by_key(|i| i.components().count())?;
        let first = path.strip_prefix(input).ok()?.components().next()?;
        let unit = input.join(first);
        let hidden = unit
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
        (!hidden).then_some(unit)
    }

    /// Note activity on `path`. A unit that is already pending has its settle timer restarted.
    fn touch(&mut self, path: &Path, activity: bool) {
        let Some(unit) = self.unit_of(path) else {
            return;
        };
        let now = Instant::now();
        match self.pending.get_mut(&unit) {
            Some(p) if activity => p.since = now,
            Some(_) => {}
            None => {
                let state = unit_state(&unit);
                self.pending.insert(unit, Pending { state, since: now });
            }
        }
    }

    fn scan(&mut self) {
        for input in self.inputs.clone() {
            let Ok(rd) = fs::read_dir(&input) else {
                tracing::warn!("cannot read input {}", input.display());
                continue;
            };
            for e in rd.flatten() {
                self.touch(&e.path(), false);
            }
        }
    }

    /// Units whose state has been stable for the settle time.
    fn ready(&mut self) -> Vec<PathBuf> {
        let now = Instant::now();
        let mut ready = Vec::new();
        let mut gone = Vec::new();
        for (unit, p) in self.pending.iter_mut() {
            if now.duration_since(p.since) < self.settle {
                continue;
            }
            let st = unit_state(unit);
            tracing::trace!("{}: {st:?}", unit.display());
            match st {
                None => gone.push(unit.clone()),
                Some(s) if Some(s) != p.state || s.partial => {
                    if s.partial && Some(s) != p.state {
                        tracing::debug!("{} has incomplete files; waiting", unit.display());
                    }
                    p.state = Some(s);
                    p.since = now;
                }
                Some(_) => ready.push(unit.clone()),
            }
        }
        for g in gone {
            self.pending.remove(&g);
        }
        for r in &ready {
            self.pending.remove(r);
        }
        ready.sort();
        ready
    }

    /// Run until the stop flag is set (SIGTERM/SIGINT).
    pub fn run(&mut self) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        let mut _watcher = None;
        if self.use_inotify {
            let mut w = notify::recommended_watcher(move |res| {
                let _ = tx.send(res);
            })
            .context("cannot start the file watcher")?;
            for input in &self.inputs {
                w.watch(input, RecursiveMode::Recursive)
                    .with_context(|| format!("cannot watch {}", input.display()))?;
            }
            _watcher = Some(w);
        }
        let mode = if self.use_inotify {
            "inotify"
        } else {
            "polling"
        };
        let scan = self
            .scan_every
            .map(|d| format!(", rescan every {}s", d.as_secs()))
            .unwrap_or_default();
        tracing::info!(
            "watching {} folder(s) ({mode}{scan}, settle {}s)",
            self.inputs.len(),
            self.settle.as_secs()
        );

        self.scan();
        let mut last_scan = Instant::now();
        let mut last_check = Instant::now() - TICK;
        while !self.stop.load(Ordering::SeqCst) {
            let wait = TICK
                .saturating_sub(last_check.elapsed())
                .max(Duration::from_millis(1));
            match rx.recv_timeout(wait) {
                Ok(ev) => self.on_event(ev),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) if self.use_inotify => {
                    anyhow::bail!("file watcher stopped unexpectedly")
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
            }
            while let Ok(ev) = rx.try_recv() {
                self.on_event(ev);
            }
            // Checking walks the pending units, and reading a directory raises inotify access
            // events of its own, so check on a fixed tick rather than after every event.
            if last_check.elapsed() < TICK {
                continue;
            }
            last_check = Instant::now();
            if let Some(every) = self.scan_every
                && last_scan.elapsed() >= every
            {
                self.scan();
                last_scan = Instant::now();
            }
            for unit in self.ready() {
                if self.stop.load(Ordering::SeqCst) {
                    break;
                }
                let mut engine = self.engine.lock().unwrap_or_else(|e| e.into_inner());
                match engine.run_paths(std::slice::from_ref(&unit)) {
                    Ok(report) => log_report(&report),
                    Err(e) => tracing::error!("{}: {e:#}", unit.display()),
                }
            }
        }
        tracing::info!("stopping");
        Ok(())
    }

    fn on_event(&mut self, ev: notify::Result<notify::Event>) {
        use notify::event::{AccessKind, AccessMode, ModifyKind};
        match ev {
            Ok(ev) => {
                let relevant = match ev.kind {
                    EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
                    EventKind::Access(_) => false,
                    // Our own hardlinks bump the source's link count (an attribute change).
                    EventKind::Modify(ModifyKind::Metadata(_)) => false,
                    _ => true,
                };
                if relevant {
                    for p in &ev.paths {
                        self.touch(p, true);
                    }
                }
            }
            Err(e) => {
                tracing::warn!("watch error: {e}; rescanning");
                self.scan();
            }
        }
    }
}

/// Log a report: operations at info level, problems at warn level, ignored files at debug.
pub fn log_report(report: &Report) {
    for ev in &report.events {
        let src = ev.src.display();
        match &ev.result {
            EventResult::Outcome(Outcome::Done {
                action,
                dst,
                replaced,
            }) => {
                let r = if *replaced {
                    " (replaced existing file)"
                } else {
                    ""
                };
                tracing::info!("{action} {src} -> {}{r}", dst.display());
            }
            EventResult::Outcome(Outcome::Planned { dst, .. }) => {
                tracing::info!("would place {src} -> {}", dst.display())
            }
            EventResult::Outcome(Outcome::Skipped { dst, reason }) => {
                tracing::debug!("skipped {src} -> {} ({reason})", dst.display())
            }
            EventResult::Ignored(why) => tracing::debug!("ignored {src}: {why}"),
            // Logged once, at warn level, when the unit is first held.
            EventResult::Held(why) => tracing::debug!("held {src}: {why}"),
            EventResult::Error(e) => tracing::warn!("{src}: {e}"),
        }
    }
}

/// Install SIGTERM/SIGINT handlers that set the returned flag.
pub fn stop_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, Arc::clone(&stop))?;
    }
    Ok(stop)
}

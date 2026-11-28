use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use afrs::action::Outcome;
use afrs::config::Config;
use afrs::journal::Undone;
use afrs::pipeline::{Engine, EventResult, Report};

fn print_report(report: &Report) {
    for ev in &report.events {
        let src = ev.src.display();
        match &ev.result {
            EventResult::Outcome(Outcome::Done {
                action,
                dst,
                replaced,
            }) => {
                let r = if *replaced { " (replaced)" } else { "" };
                println!("{action:<9} {src} -> {}{r}", dst.display());
            }
            EventResult::Outcome(Outcome::Planned { dst, replaces, .. }) => {
                let r = if *replaces { " (would replace)" } else { "" };
                println!("would     {src} -> {}{r}", dst.display());
            }
            EventResult::Outcome(Outcome::Skipped { dst, reason }) => {
                println!("skipped   {src} -> {} ({reason})", dst.display());
            }
            EventResult::Ignored(why) => tracing::debug!("ignored {src}: {why}"),
            EventResult::Held(why) => println!("held      {src} ({why})"),
            EventResult::Error(e) => println!("error     {src}: {e}"),
        }
    }
    eprintln!(
        "{} done, {} planned, {} skipped, {} held for review, {} ignored, {} failed",
        report.done(),
        report.planned(),
        report.skipped(),
        report.held(),
        report.ignored(),
        report.errors()
    );
}

/// af.rs: automatic file rename service.
#[derive(Debug, Parser)]
#[command(version, about, long_about = None)]
struct Cli {
    /// Config file (default: $AF_CONFIG, then /config/af.toml if present).
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Increase log verbosity (-v debug, -vv trace). Overridden by $AF_LOG / $RUST_LOG.
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Watch the configured input folders and process files as they arrive (default).
    Watch,
    /// Process the configured input folders (or the given paths) once and exit.
    Run {
        /// Files or directories to process; must be inside a configured watch input.
        paths: Vec<PathBuf>,
        /// Override the action for this run (e.g. `test` for a dry run).
        #[arg(long)]
        action: Option<afrs::config::Action>,
    },
    /// Load and validate the configuration, then print a summary.
    CheckConfig,
    /// Revert the most recent operations recorded in the journal.
    Undo {
        /// Number of operations to revert.
        #[arg(long, default_value_t = 1)]
        last: usize,
    },
}

fn init_logging(verbose: u8) {
    use tracing_subscriber::EnvFilter;
    let default = match verbose {
        0 => "info",
        1 => "debug",
        _ => "trace",
    };
    let filter = std::env::var("AF_LOG")
        .ok()
        .or_else(|| std::env::var("RUST_LOG").ok())
        .and_then(|s| EnvFilter::try_new(s).ok())
        .unwrap_or_else(|| EnvFilter::new(format!("afrs={default},warn")));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();
}

fn load_config(cli: &Cli) -> Result<Config> {
    let cfg = Config::load(cli.config.as_deref(), |k| std::env::var(k).ok())?;
    cfg.validate()?;
    Ok(cfg)
}

fn run(cli: Cli) -> Result<()> {
    match cli.command.as_ref().unwrap_or(&Command::Watch) {
        Command::CheckConfig => {
            let cfg = load_config(&cli)?;
            println!("config OK: {} watch folder(s)", cfg.watch.len());
            for w in &cfg.watch {
                println!(
                    "  {} -> {} [kind={}, action={}, conflict={}]",
                    w.input.display(),
                    w.output.display(),
                    w.kind,
                    w.action(&cfg.general),
                    w.conflict(&cfg.general),
                );
            }
            let tmdb = if cfg.metadata.tmdb_api_key.is_some() {
                "enabled"
            } else {
                "disabled"
            };
            let books = if cfg.metadata.books_url.is_empty() {
                "disabled"
            } else {
                "enabled"
            };
            println!("  metadata: tmdb {tmdb}, books {books}");
            let web = match (&cfg.web.listen, &cfg.web.password) {
                (Some(l), Some(_)) => format!("http://{l} (password protected)"),
                (Some(l), None) => format!("http://{l} (no password)"),
                (None, _) => "disabled".into(),
            };
            println!(
                "  web UI: {web}; uncertain files: {}",
                cfg.general.uncertain(&cfg.web)
            );
            if cfg.general.uncertain(&cfg.web) == afrs::config::Uncertain::Hold
                && cfg.web.listen.is_none()
            {
                println!(
                    "  warning: uncertain files are held but the web UI is off; they only show up in the log"
                );
            }
            Ok(())
        }
        Command::Run { paths, action } => {
            let cfg = load_config(&cli)?;
            let mut engine = Engine::new(cfg, *action)?;
            let report = if paths.is_empty() {
                engine.run_all()
            } else {
                engine.run_paths(paths)?
            };
            print_report(&report);
            if report.errors() > 0 {
                anyhow::bail!("{} file(s) failed", report.errors());
            }
            Ok(())
        }
        Command::Undo { last } => {
            let cfg = load_config(&cli)?;
            let exec = afrs::action::Executor::new(cfg.general.fallback_copy);
            let mut journal = afrs::journal::Journal::open(&cfg.general.journal, true)?;
            let undone = journal.undo(*last, &exec)?;
            if undone.is_empty() {
                println!("nothing to undo");
            }
            for u in undone {
                match u {
                    Undone::Removed(p) => println!("removed   {}", p.display()),
                    Undone::MovedBack { from, to } => {
                        println!("moved     {} -> {}", from.display(), to.display())
                    }
                    Undone::Missing(p) => println!("missing   {} (already gone)", p.display()),
                }
            }
            Ok(())
        }
        Command::Watch => {
            let cfg = load_config(&cli)?;
            if !cfg.general.inotify && cfg.general.scan_interval_secs == 0 {
                anyhow::bail!(
                    "inotify is off and scan_interval_secs is 0: nothing would ever be processed"
                );
            }
            let stop = afrs::watcher::stop_flag()?;
            let web = cfg.web.clone();
            let engine = std::sync::Arc::new(std::sync::Mutex::new(Engine::new(cfg, None)?));
            if let Some(listen) = &web.listen {
                let (addr, _) = afrs::web::spawn(listen, web.password.clone(), engine.clone())?;
                let auth = if web.password.is_some() {
                    ""
                } else {
                    " (no password set)"
                };
                tracing::info!("review UI on http://{addr}{auth}");
            }
            afrs::watcher::Daemon::new(engine, stop)?.run()
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(cli.verbose);
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use afrs::action::Outcome;
use afrs::config::Config;
use afrs::journal::Undone;
use afrs::meta::Lookup;
use afrs::pipeline::{Engine, EventResult, Fix, Report};

/// musl's allocator (the static Docker image) is slow under the multithreaded load of the
/// database and the web server; mimalloc is much faster there. glibc's is fine and leaner.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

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
    /// Import one file or folder by hand, with your own metadata.
    ///
    /// For something the automatic identification or the metadata providers do not know.
    /// Values detected from the name and embedded tags are used unless you `--set` them;
    /// `--set key=` (empty) removes a detected value. A folder moves as one unit.
    ///
    /// Example: afrs import "/data/downloads/books/scan.pdf" --kind ebook
    ///   --set title="My Book" --set author="Jane Doe" --set series="Saga" --set series_index=2
    Import {
        /// File or folder to import; must be inside a configured watch input.
        path: PathBuf,
        /// Kind of media: tv, movie, ebook, audiobook or generic (default: detected).
        #[arg(short, long)]
        kind: Option<afrs::config::Kind>,
        /// A naming variable, as `key=value` (e.g. `title=My Book`). Repeatable.
        #[arg(short, long = "set", value_name = "KEY=VALUE")]
        set: Vec<String>,
        /// Naming format for this import only (default: the watch's format).
        #[arg(long)]
        format: Option<String>,
        /// Exact destination relative to the library; overrides the format. A trailing `/`
        /// keeps the file name.
        #[arg(long)]
        dest: Option<String>,
        /// Also look up online metadata with these values.
        #[arg(long)]
        lookup: bool,
        /// Override the action (e.g. `test` to only show where it would go).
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
            engine.flush()?;
            if report.errors() > 0 {
                anyhow::bail!("{} file(s) failed", report.errors());
            }
            Ok(())
        }
        Command::Import {
            path,
            kind,
            set,
            format,
            dest,
            lookup,
            action,
        } => {
            let cfg = load_config(&cli)?;
            let mut engine = Engine::new(cfg, *action)?;
            let item = engine.manual_item(path, *kind)?;
            let mut vars = item.vars.clone();
            for kv in set {
                let Some((k, v)) = kv.split_once('=') else {
                    anyhow::bail!("--set expects KEY=VALUE, got `{kv}`");
                };
                let (k, v) = (k.trim(), v.trim());
                if k.is_empty() {
                    anyhow::bail!("--set expects KEY=VALUE, got `{kv}`");
                }
                if v.is_empty() {
                    vars.remove(k);
                } else {
                    vars.insert(k.to_string(), v.to_string());
                }
            }
            let fix = Fix {
                kind: item.kind,
                vars: vars.into_iter().collect(),
                format: format.clone(),
                dest: dest.clone(),
                lookup: *lookup,
            };
            let (plan, events) = engine.import(path, &fix)?;
            match &plan.lookup {
                Some(Lookup::Matched) => eprintln!("metadata lookup: matched"),
                Some(Lookup::NoMatch) => {
                    eprintln!("metadata lookup: no clear match, using your values")
                }
                Some(Lookup::Failed(e)) => {
                    eprintln!("metadata lookup failed ({e}), using your values")
                }
                Some(Lookup::NoProvider) => {
                    eprintln!("metadata lookup: no provider for {}", fix.kind)
                }
                None => {}
            }
            let report = Report { events };
            print_report(&report);
            if report.errors() > 0 {
                anyhow::bail!("{} file(s) failed", report.errors());
            }
            Ok(())
        }
        Command::Undo { last } => {
            let cfg = load_config(&cli)?;
            let exec = afrs::action::Executor::new(cfg.general.fallback_copy);
            let store = std::sync::Arc::new(afrs::store::Store::for_config(&cfg.general, true)?);
            let mut journal = afrs::journal::Journal::open(store.clone(), true)?;
            let undone = journal.undo(*last, &exec);
            store.flush()?;
            let undone = undone?;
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
    // SurrealDB's storage thread pool defaults to 16 workers, sized for a database server.
    // afrs runs a few small queries at a time: use its minimum unless set explicitly.
    if std::env::var_os("SURREAL_KVS_THREADPOOL_SIZE").is_none() {
        // SAFETY: nothing else runs yet; no other thread can read the environment.
        unsafe { std::env::set_var("SURREAL_KVS_THREADPOOL_SIZE", "4") };
    }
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

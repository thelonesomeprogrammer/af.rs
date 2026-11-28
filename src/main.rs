use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use afrs::config::Config;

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
            Ok(())
        }
        Command::Watch | Command::Run { .. } | Command::Undo { .. } => {
            let _cfg = load_config(&cli)?;
            anyhow::bail!("not implemented yet")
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

//! barrage CLI entry point.

mod orchestrator;
mod runtime;
mod signal;

use barrage_core::ShutdownToken;
use barrage_scenario::{ScenarioPlan, load_yaml};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(name = "barrage", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Validate a scenario configuration and exit.
    Validate {
        /// Path to YAML scenario.
        config: PathBuf,
    },
    /// Run a scenario.
    Run {
        /// Path to YAML scenario.
        config: PathBuf,
        /// Override the JSON output path.
        #[arg(long)]
        json: Option<PathBuf>,
        /// Treat any failed check as run-level failure (exit code 1).
        #[arg(long)]
        check: bool,
    },
}

fn main() -> ExitCode {
    install_tracing();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Validate { config } => match load_yaml(&config) {
            Ok(plan) => {
                println!(
                    "OK: {} (target {}, stages {})",
                    plan.name,
                    plan.target,
                    plan.load.stages.len()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("config error: {e}");
                ExitCode::from(2)
            }
        },
        Cmd::Run {
            config,
            json,
            check,
        } => {
            let plan = match load_yaml(&config) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("config error: {e}");
                    return ExitCode::from(2);
                }
            };
            run(plan, json, check)
        }
    }
}

fn run(plan: ScenarioPlan, json: Option<PathBuf>, check: bool) -> ExitCode {
    let shutdown = ShutdownToken::new();
    if let Err(e) = signal::install(shutdown.clone()) {
        eprintln!("warning: signal install failed: {e}");
    }
    let opts = orchestrator::RunOptions {
        plan,
        shutdown,
        json_path_override: json,
    };
    match orchestrator::run(opts) {
        Ok(outcome) => {
            if check {
                let any_failed = outcome
                    .report
                    .scenarios
                    .iter()
                    .flat_map(|s| &s.checks)
                    .any(|c| c.failed > 0);
                if any_failed {
                    return ExitCode::from(1);
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("runtime error: {e}");
            ExitCode::from(3)
        }
    }
}

fn install_tracing() {
    let level = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(level)
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
}

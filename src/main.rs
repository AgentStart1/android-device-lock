mod adb;
mod cancel;
mod lease;
mod server;
mod status;

use clap::{Parser, Subcommand};
use std::{path::PathBuf, process::ExitCode};

const DEFAULT_LOCK: &str = "/data/local/tmp/android-device-test.lock.d";

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Acquire an exclusive lease, waiting up to the requested timeout.
    Acquire(lease::Options),
    /// Extend a lease with the matching local token.
    Renew(lease::Options),
    /// Remove a lease with the matching local token.
    Release(lease::Options),
    /// Print a read-only JSON snapshot of device leases.
    Status,
    /// Serve read-only status over MCP stdio with the specified HTML panel.
    Serve {
        #[arg(long)]
        panel: PathBuf,
    },
}

fn main() -> ExitCode {
    use lease::Operation::*;
    let (operation, options) = match Cli::parse().action {
        Action::Acquire(o) => (Acquire, o),
        Action::Renew(o) => (Renew, o),
        Action::Release(o) => (Release, o),
        action => {
            return match observe(action) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            };
        }
    };
    if let Err(e) = options.validate(operation) {
        eprintln!("{e}");
        return ExitCode::from(2);
    }
    if let Err(e) = cancel::install() {
        eprintln!("Cannot register cancellation handler: {e}");
        return ExitCode::FAILURE;
    }
    match lease::run(operation, options) {
        Ok(message) => {
            eprintln!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(error.code() as u8)
        }
    }
}

fn observe(action: Action) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            if let Action::Serve { panel } = action {
                server::serve(std::fs::read_to_string(panel)?).await
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status::snapshot().await?)?
                );
                Ok(())
            }
        })
}

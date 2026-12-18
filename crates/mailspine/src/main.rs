//! The `mailspine` executable: runs the engine as a service and provides the
//! command line.

mod cli;
mod output;

use std::io::{self, IsTerminal};
use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

/// Sends logs to stderr, so stdout stays free for command output.
///
/// `MAILSPINE_LOG` sets the filter with the same syntax as `RUST_LOG` (default
/// `info`). `MAILSPINE_LOG_FORMAT=json` prints one JSON object per line.
fn init_logging() {
    let filter =
        EnvFilter::try_from_env("MAILSPINE_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    // At trace level these libraries log the LOGIN command with the password and raw message data.
    let filter = ["async_imap=off", "lettre=off"]
        .into_iter()
        .fold(filter, |filter, off| {
            filter.add_directive(off.parse().expect("a fixed, valid filter directive"))
        });
    let logs = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .with_file(true)
        .with_line_number(true);
    if std::env::var("MAILSPINE_LOG_FORMAT").is_ok_and(|format| format == "json") {
        logs.json().init();
    } else {
        logs.init();
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = cli::Cli::parse();
    init_logging();
    let json = cli.json;
    match cli::run(cli).await {
        Ok(code) => code,
        Err(error) => {
            output::error(json, &error);
            ExitCode::FAILURE
        }
    }
}

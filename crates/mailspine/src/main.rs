//! The `mailspine` executable: runs the engine as a service and provides the
//! command line.

use std::io::{self, IsTerminal};

use tracing_subscriber::EnvFilter;

/// Sends logs to stderr, so stdout stays free for command output.
///
/// `MAILSPINE_LOG` sets the filter with the same syntax as `RUST_LOG` (default
/// `info`). `MAILSPINE_LOG_FORMAT=json` prints one JSON object per line.
fn init_logging() {
    let filter =
        EnvFilter::try_from_env("MAILSPINE_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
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

fn main() {
    init_logging();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "mailspine has no engine yet, exiting"
    );
}

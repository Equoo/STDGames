//! `stdgames client start|stop|status`: stores and tools games depend on.

use std::sync::atomic::AtomicBool;

use clap::Subcommand;
use stdg_core::ClientConfig;
use stdg_launcher::clients::{self, Client, ClientEvent, DEFAULT_MODE, Ready, StopOutcome};

pub(crate) use stdg_launcher::clients::{is_running, parse_need};

#[derive(Debug, Subcommand)]
pub(crate) enum ClientCommand {
    /// Start a client in the background and wait until it is ready.
    Start {
        /// Client id: `clients/<id>.toml`.
        id: String,
        #[arg(long, default_value = DEFAULT_MODE)]
        mode: String,
        /// Run in this terminal instead, like `run`.
        #[arg(long)]
        foreground: bool,
    },
    /// Ask a running client to quit, then kill it after `stop_timeout`.
    Stop {
        /// Client id.
        #[arg(required_unless_present = "all")]
        id: Option<String>,
        /// Every client this launcher started, e.g. at logout.
        #[arg(long, conflicts_with = "id")]
        all: bool,
        #[arg(long, default_value = DEFAULT_MODE)]
        mode: String,
    },
    /// Show whether clients are running and ready.
    Status {
        /// Client id; every client when unset.
        id: Option<String>,
        #[arg(long, default_value = DEFAULT_MODE)]
        mode: String,
    },
}

/// Prints what a client operation reports.
#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
fn print(event: ClientEvent) {
    match event {
        ClientEvent::SettingUp { id, creates } => println!("client {id}: setting up {creates}"),
        ClientEvent::Starting { id, log } => {
            println!("client {id}: starting (log: {})", log.display());
        }
        ClientEvent::Waiting { id, timeout } => println!(
            "client {id}: waiting until ready (up to {}s; log in if it asks)",
            timeout.as_secs()
        ),
        ClientEvent::Killing { id } => println!("client {id}: still running, killing it"),
        ClientEvent::Stopped { id, outcome } => print_stopped(&id, outcome),
        ClientEvent::StopFailed { id, error } => tracing::error!("stopping {id}: {error}"),
    }
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
fn print_stopped(id: &str, outcome: StopOutcome) {
    match outcome {
        StopOutcome::External => println!("client {id}: started outside stdgames, left running"),
        StopOutcome::NotRunning => println!("client {id}: not running"),
        StopOutcome::Stopped => println!("client {id}: stopped"),
    }
}

/// Runs the client's `setup` command when what it creates is missing.
pub(crate) fn setup(id: &str, config: &ClientConfig) -> anyhow::Result<()> {
    clients::setup(id, config, print, &AtomicBool::new(false))
}

/// Starts the client unless it runs, then waits until it is ready.
#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn ensure(id: &str, mode: &str) -> anyhow::Result<()> {
    match clients::ensure(id, mode, None, print, &AtomicBool::new(false))? {
        Ready::External => println!("client {id}: ready (started outside stdgames)"),
        Ready::Managed => println!("client {id}: ready"),
    }
    Ok(())
}

fn stop(id: &str, mode: &str) -> anyhow::Result<()> {
    let outcome = clients::stop(id, mode, print)?;
    print_stopped(id, outcome);
    Ok(())
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
fn status(id: Option<&str>, mode: &str) {
    for client in clients::status(id, mode) {
        println!("{}: {}", client.id, client.state);
        if !client.pids.is_empty() {
            println!("  pids: {:?}", client.pids);
        }
        if let Some(log) = &client.log {
            println!("  log: {}", log.display());
        }
    }
}

pub(crate) fn run(command: ClientCommand) -> anyhow::Result<()> {
    match command {
        ClientCommand::Start {
            id,
            mode,
            foreground,
        } => {
            if foreground || Client::load(&id, &mode)?.config().interactive {
                crate::run::run(
                    &id,
                    &mode,
                    None,
                    stdg_launcher::plan::Source::Local,
                    crate::run::Program::Game,
                )
                .map(|_| ())
            } else {
                ensure(&id, &mode)
            }
        }
        ClientCommand::Stop {
            id: Some(id), mode, ..
        } => stop(&id, &mode),
        ClientCommand::Stop { id: None, .. } => clients::stop_all(print),
        ClientCommand::Status { id, mode } => {
            status(id.as_deref(), &mode);
            Ok(())
        }
    }
}

/// `stdgames session end`: stops the clients with `stop_after = "session"`.
pub(crate) fn session_end() -> anyhow::Result<()> {
    clients::end_session(print)
}

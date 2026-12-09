//! `stdgames install|update|uninstall|download`: games from the game server.

use std::io::IsTerminal as _;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use clap::Subcommand;
use stdg_download::lan::{Lan, Shares};
use stdg_download::{InUse, Remote};
use stdg_launcher::downloads::{
    self, Downloads, InstallEvent, InstallOutcome, InstallProgress, InstallReport, LocalState,
};
use stdg_launcher::storage::human;
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, Subcommand)]
pub(crate) enum DownloadCommand {
    /// Save the game server's download token (asked, not echoed).
    Token,
    /// List the games the token may download, and which are installed.
    List,
    /// The installed games, their versions and folders.
    Status,
    /// Share the installed games with the LAN until stopped.
    Serve,
}

/// Shows installs on stderr: a progress line, then what was fetched.
struct Printer {
    tty: bool,
    /// Also say when a game is up to date.
    up_to_date: bool,
    /// The last progress line, while an install runs.
    shown: Mutex<Option<Instant>>,
}

impl Printer {
    fn new(up_to_date: bool) -> Self {
        Self {
            tty: std::io::stderr().is_terminal(),
            up_to_date,
            shown: Mutex::new(None),
        }
    }

    #[expect(clippy::print_stdout, clippy::print_stderr, reason = "progress")]
    fn event(&self, event: InstallEvent) {
        match event {
            InstallEvent::Started { .. } => {
                *self.shown.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            }
            InstallEvent::LanUnavailable(e) => tracing::warn!("LAN sharing off: {e}"),
            InstallEvent::Progress(p) => {
                let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
                let every = if self.tty { 1 } else { 10 };
                if shown.is_some_and(|last| last.elapsed() < Duration::from_secs(every)) {
                    return;
                }
                *shown = Some(Instant::now());
                let line = progress_line(&p);
                if self.tty {
                    eprint!("\r\x1b[2K{line}");
                } else {
                    eprintln!("{line}");
                }
            }
            InstallEvent::Finished(report) => {
                self.end();
                match &report.outcome {
                    InstallOutcome::Installed { version } => eprintln!(
                        "{}: {version} installed in {}s ({} from the game server, {} from the LAN, {} reused)",
                        report.game,
                        report.elapsed.as_secs(),
                        human(report.from_server()),
                        human(report.from_lan),
                        human(report.reused)
                    ),
                    InstallOutcome::UpToDate if self.up_to_date => {
                        println!("{}: up to date", report.game);
                    }
                    InstallOutcome::UpToDate => {}
                }
            }
        }
    }

    /// After an install: clears its progress line.
    #[expect(clippy::print_stderr, reason = "progress")]
    fn end(&self) {
        let running = self
            .shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .is_some();
        if running && self.tty {
            eprint!("\r\x1b[2K");
        }
    }

    /// Ends what `result` left running.
    fn finish<T>(&self, result: anyhow::Result<T>) -> anyhow::Result<T> {
        self.end();
        result
    }
}

fn progress_line(p: &InstallProgress) -> String {
    format!(
        "{}: {} / {} ({}/s)",
        p.game,
        human(p.done),
        human(p.total),
        human(p.rate())
    )
}

/// Installs or updates `game`, showing progress on stderr.
fn install(d: &Downloads, remote: &Remote, game: &str) -> anyhow::Result<InstallReport> {
    let printer = Printer::new(false);
    printer.finish(d.install(remote, game, |e| printer.event(e), &AtomicBool::new(false)))
}

/// Before a launch: installs or updates the game, then keeps its version in use.
pub(crate) fn ensure_for_launch(game_id: &str) -> anyhow::Result<Option<InUse>> {
    let Some(game) = downloads::install_id(game_id)? else {
        return Ok(None);
    };
    let d = Downloads::load()?;
    let updated = d.remote().and_then(|r| install(&d, &r, &game));
    if let Err(e) = updated {
        if d.installed(&game)?.is_none() {
            return Err(e);
        }
        tracing::warn!("{e:#}; launching the installed version");
    }
    let (_, in_use) = InUse::hold(&d.dir, &game)?.context("not installed")?;
    Ok(Some(in_use))
}

pub(crate) fn install_command(game_id: &str) -> anyhow::Result<()> {
    let printer = Printer::new(true);
    let installed = downloads::install(game_id, |e| printer.event(e), &AtomicBool::new(false));
    printer.finish(installed).map(drop)
}

/// Updates `game_id`, or every installed game.
pub(crate) fn update_command(game_id: Option<&str>) -> anyhow::Result<()> {
    let printer = Printer::new(true);
    let updated = downloads::update(game_id, |e| printer.event(e), &AtomicBool::new(false));
    printer.finish(updated).map(drop)
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn uninstall_command(game_id: &str) -> anyhow::Result<()> {
    let uninstalled = downloads::uninstall(game_id)?;
    let game = &uninstalled.game;
    if uninstalled.removed {
        println!("{game}: removed");
    } else {
        println!("{game}: not installed");
    }
    Ok(())
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(command: DownloadCommand) -> anyhow::Result<()> {
    let d = Downloads::load()?;
    match command {
        DownloadCommand::Token => {
            let token = Zeroizing::new(rpassword::prompt_password("Download token: ")?);
            let path = d.set_token(&token)?;
            println!("token kept in {}", path.display());
        }
        DownloadCommand::List => {
            for game in d.server_games(&d.remote()?)? {
                let game = game?;
                let here = match game.local {
                    LocalState::Installed => "installed",
                    LocalState::UpdateAvailable => "update available",
                    LocalState::Absent => "",
                };
                println!(
                    "{:<24} {:<20} {:>10}  {here}",
                    game.game,
                    game.version,
                    human(game.size)
                );
            }
        }
        DownloadCommand::Serve => {
            let config = d.lan.clone().context("[download.lan] enabled = false")?;
            let shares = Shares::default();
            shares.sync_installed(&d.dir)?;
            let lan = Lan::start(&config, shares.clone(), true)?;
            println!(
                "sharing {} installed versions on port {} (Ctrl-C to stop)",
                shares.states().len(),
                lan.serving_port().unwrap_or(0)
            );
            loop {
                std::thread::sleep(Duration::from_secs(30));
                if let Err(e) = shares.sync_installed(&d.dir) {
                    tracing::warn!("{e}");
                }
            }
        }
        DownloadCommand::Status => {
            for game in d.status()? {
                let i = game?;
                println!(
                    "{:<24} {:<20} {:>10}  {}",
                    i.game,
                    i.version,
                    human(i.size),
                    i.dir.display()
                );
            }
        }
    }
    Ok(())
}

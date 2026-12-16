//! `stdgames install|update|uninstall|download`: games from the game server.

use std::io::IsTerminal as _;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use clap::Subcommand;
use stdg_core::Plan;
use stdg_download::InUse;
use stdg_download::lan::{Lan, Shares};
use stdg_launcher::downloads::{
    self, Downloads, InstallEvent, InstallOutcome, InstallProgress, LocalState, Wanted,
};
use stdg_launcher::plan::Source;
use stdg_launcher::storage::human;

#[derive(Debug, Clone, Copy, Subcommand)]
pub(crate) enum DownloadCommand {
    /// List the games on the game server, and which are installed.
    List,
    /// The installed games, their versions and folders.
    Status,
    /// Share the installed games with the LAN until stopped.
    Serve,
    /// Fetch the packages of `[download] preload` ahead of the first launch.
    Preload,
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
                if shown.is_some_and(|last| last.elapsed() < Duration::from_secs(1)) {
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
    // The launcher's UI reads this line (`launch_progress.rs`).
    match p.fraction() {
        Some(fraction) => format!(
            "downloading {}: {:.0}% ({} / {}, {}/s)",
            p.game,
            fraction * 100.0,
            human(p.done),
            human(p.total),
            human(p.rate())
        ),
        None => format!("downloading {}: checking", p.game),
    }
}

/// Before a launch: installs or updates the game (unless played from the
/// remote storage) and the packages its mode uses, together, then keeps
/// their versions in use.
pub(crate) fn ensure_for_launch(plan: &Plan, source: Source) -> anyhow::Result<Vec<InUse>> {
    let mut wanted = Vec::new();
    if source == Source::Local {
        wanted.extend(downloads::install_id(&plan.game_id.0)?.map(Wanted::game));
    }
    wanted.extend(plan.packages.iter().map(Wanted::package));
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let d = Downloads::load()?;
    let printer = Printer::new(false);
    let never = AtomicBool::new(false);
    let updated = d
        .remote()
        .and_then(|r| d.install_all(&r, &wanted, |e| printer.event(e), &never));
    if let Err(e) = printer.finish(updated) {
        for w in &wanted {
            if d.installed(&w.id)?.is_none() {
                return Err(e);
            }
        }
        tracing::warn!("{e:#}; launching the installed version");
    }
    wanted
        .iter()
        .map(|w| {
            let held = InUse::hold(&d.dir, &w.id)?;
            let (_, in_use) = held.with_context(|| format!("{} is not installed", w.id))?;
            Ok(in_use)
        })
        .collect()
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
        DownloadCommand::Preload => {
            let printer = Printer::new(true);
            let never = AtomicBool::new(false);
            printer.finish(d.preload(|e| printer.event(e), &never))?;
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

//! `stdgames install|update|uninstall|download`: games from the game server.

use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use clap::Subcommand;
use stdg_core::{GameId, PartialGameConfig};
use stdg_download::lan::{Lan, LanConfig, LanSource, Shares};
use stdg_download::{InUse, Outcome, Progress, Remote, Source, installed};
use stdg_plan::expand_global;

use crate::defaults::load_global_defaults;
use crate::loading::find_game_config;
use crate::storage::human;

const THREADS: usize = 8;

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

struct Settings {
    server: Option<String>,
    token_file: PathBuf,
    dir: PathBuf,
    lan: Option<LanConfig>,
}

fn settings() -> anyhow::Result<Settings> {
    let global = load_global_defaults()?;
    let d = &global.download;
    let expand = |what: &str, value: &str| {
        expand_global(value, &global)
            .map_err(|e| anyhow::anyhow!("defaults/global.toml [download] {what}: {e}"))
    };
    Ok(Settings {
        server: d.server.as_deref().map(|s| expand("server", s)).transpose()?,
        token_file: PathBuf::from(expand("token_file", &d.token_file)?),
        dir: PathBuf::from(expand("dir", &d.dir)?),
        lan: d.lan.enabled.then(|| LanConfig {
            port: d.lan.port,
            peers: d.lan.peers.clone(),
        }),
    })
}

fn remote(s: &Settings) -> anyhow::Result<Remote> {
    let server = s
        .server
        .as_deref()
        .context("no game server: set `server` in [download] of defaults/global.toml")?;
    let token = std::fs::read_to_string(&s.token_file).with_context(|| {
        format!(
            "no download token in {}; run `stdgames download token`",
            s.token_file.display()
        )
    })?;
    Ok(Remote::new(server, &token))
}

/// The game server id of the game config `game_id`, if it has `install`.
fn install_id(game_id: &str) -> anyhow::Result<Option<String>> {
    let Some(path) = find_game_config(&GameId(game_id.to_string())) else {
        bail!("no config file found for `{game_id}`");
    };
    let raw = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let game: PartialGameConfig =
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    Ok(game.install.map(|i| i.game))
}

fn require_install_id(game_id: &str) -> anyhow::Result<String> {
    install_id(game_id)?
        .with_context(|| format!("`{game_id}` has no `install = {{ game = \"...\" }}`"))
}

/// Installs or updates `game`, showing progress on stderr.
#[expect(clippy::print_stderr, reason = "progress")]
fn install(s: &Settings, remote: &Remote, game: &str) -> anyhow::Result<Outcome> {
    let progress = Progress::default();
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let tty = std::io::stderr().is_terminal();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut last = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                let every = if tty { 1 } else { 10 };
                if last.elapsed() < Duration::from_secs(every) {
                    continue;
                }
                last = Instant::now();
                let line = progress_line(game, &progress, started);
                if tty {
                    eprint!("\r\x1b[2K{line}");
                } else {
                    eprintln!("{line}");
                }
            }
        });
        let result = fetch(s, remote, game, &progress);
        stop.store(true, Ordering::Relaxed);
        result
    });
    if tty {
        eprint!("\r\x1b[2K");
    }
    let (outcome, from_lan) = result.with_context(|| format!("installing {game}"))?;
    if let Outcome::Installed { version, .. } = &outcome {
        let downloaded = progress.downloaded.load(Ordering::Relaxed);
        eprintln!(
            "{game}: {version} installed in {}s ({} from the game server, {} from the LAN, {} reused)",
            started.elapsed().as_secs(),
            human(downloaded.saturating_sub(from_lan)),
            human(from_lan),
            human(progress.copied.load(Ordering::Relaxed) + progress.resumed.load(Ordering::Relaxed))
        );
    }
    Ok(outcome)
}

/// Installs through LAN peers when `[download.lan]` allows; returns the bytes they gave.
fn fetch(
    s: &Settings,
    remote: &Remote,
    game: &str,
    progress: &Progress,
) -> Result<(Outcome, u64), stdg_download::Error> {
    let lan = s.lan.as_ref().and_then(|config| {
        Lan::start(config, Shares::default(), false)
            .inspect_err(|e| tracing::warn!("LAN sharing off: {e}"))
            .ok()
    });
    let Some(lan) = lan else {
        return stdg_download::install(&s.dir, game, remote, THREADS, progress).map(|o| (o, 0));
    };
    let source = LanSource::new(&lan, remote);
    let outcome = stdg_download::install(&s.dir, game, &source as &dyn Source, THREADS, progress)?;
    Ok((outcome, source.from_lan.load(Ordering::Relaxed)))
}

fn progress_line(game: &str, p: &Progress, started: Instant) -> String {
    let secs = started.elapsed().as_secs().max(1);
    let rate = p.downloaded.load(Ordering::Relaxed) / secs;
    format!(
        "{game}: {} / {} ({}/s)",
        human(p.done()),
        human(p.total.load(Ordering::Relaxed)),
        human(rate)
    )
}

/// Before a launch: installs or updates the game, then keeps its version in use.
pub(crate) fn ensure_for_launch(game_id: &str) -> anyhow::Result<Option<InUse>> {
    let Some(game) = install_id(game_id)? else {
        return Ok(None);
    };
    let s = settings()?;
    let updated = remote(&s).and_then(|r| install(&s, &r, &game));
    if let Err(e) = updated {
        if installed(&s.dir, &game)?.is_none() {
            return Err(e);
        }
        tracing::warn!("{e:#}; launching the installed version");
    }
    let (_, in_use) = InUse::hold(&s.dir, &game)?.context("not installed")?;
    Ok(Some(in_use))
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn install_command(game_id: &str) -> anyhow::Result<()> {
    let game = require_install_id(game_id)?;
    let s = settings()?;
    if let Outcome::UpToDate(_) = install(&s, &remote(&s)?, &game)? {
        println!("{game}: up to date");
    }
    Ok(())
}

/// Updates `game_id`, or every installed game.
#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn update_command(game_id: Option<&str>) -> anyhow::Result<()> {
    let s = settings()?;
    let games = match game_id {
        Some(id) => vec![require_install_id(id)?],
        None => installed_games(&s)?,
    };
    let remote = remote(&s)?;
    for game in games {
        if let Outcome::UpToDate(_) = install(&s, &remote, &game)? {
            println!("{game}: up to date");
        }
    }
    Ok(())
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn uninstall_command(game_id: &str) -> anyhow::Result<()> {
    let game = require_install_id(game_id)?;
    let s = settings()?;
    if stdg_download::uninstall(&s.dir, &game)? {
        println!("{game}: removed");
    } else {
        println!("{game}: not installed");
    }
    Ok(())
}

fn installed_games(s: &Settings) -> anyhow::Result<Vec<String>> {
    let mut games = Vec::new();
    let entries = match std::fs::read_dir(&s.dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(games),
        Err(e) => return Err(e).context(s.dir.display().to_string()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.path().join("current").is_symlink()
            && let Some(name) = entry.file_name().to_str()
        {
            games.push(name.to_string());
        }
    }
    games.sort();
    Ok(games)
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn run(command: DownloadCommand) -> anyhow::Result<()> {
    let s = settings()?;
    match command {
        DownloadCommand::Token => {
            let token = rpassword::prompt_password("Download token: ")?;
            if token.trim().is_empty() {
                bail!("empty token");
            }
            save_private(&s.token_file, token.trim())?;
            println!("token kept in {}", s.token_file.display());
        }
        DownloadCommand::List => {
            for (game, version, size) in remote(&s)?.games()? {
                let here = match installed(&s.dir, &game)? {
                    Some(i) if i.manifest.version == version => "installed",
                    Some(_) => "update available",
                    None => "",
                };
                println!("{game:<24} {version:<20} {:>10}  {here}", human(size));
            }
        }
        DownloadCommand::Serve => {
            let config = s.lan.clone().context("[download.lan] enabled = false")?;
            let shares = Shares::default();
            shares.sync_installed(&s.dir)?;
            let lan = Lan::start(&config, shares.clone(), true)?;
            println!(
                "sharing {} installed versions on port {} (Ctrl-C to stop)",
                shares.states().len(),
                lan.serving_port().unwrap_or(0)
            );
            loop {
                std::thread::sleep(Duration::from_secs(30));
                if let Err(e) = shares.sync_installed(&s.dir) {
                    tracing::warn!("{e}");
                }
            }
        }
        DownloadCommand::Status => {
            for game in installed_games(&s)? {
                if let Some(i) = installed(&s.dir, &game)? {
                    println!(
                        "{game:<24} {:<20} {:>10}  {}",
                        i.manifest.version,
                        human(i.manifest.size()),
                        i.dir.display()
                    );
                }
            }
        }
    }
    Ok(())
}

fn save_private(path: &std::path::Path, text: &str) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| path.display().to_string())?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

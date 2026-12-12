//! Games from the game server: the download token, what is installed, what
//! the server has, and installing, updating and removing games.
//!
//! Settings come from `[download]` of `defaults/global.toml`. A game config
//! downloads with `install = { game = "<server id>" }`; functions taking a
//! `game_id` take the config's id, the others the server id.
//!
//! An install resumes where it stopped: a cancelled one (its `cancel` flag
//! set) is left exactly like an interrupted one, and the next install of the
//! game picks it up.
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//! use stdg_launcher::downloads::{self, InstallEvent};
//!
//! let cancel = AtomicBool::new(false); // set it from another thread to pause
//! let installed = downloads::install(
//!     "repo",
//!     |event| {
//!         if let InstallEvent::Progress(p) = event {
//!             println!("{:.0}%", p.fraction().unwrap_or(0.0) * 100.0);
//!         }
//!     },
//!     &cancel,
//! );
//! match installed {
//!     Ok(report) => println!("{}: {:?}", report.game, report.outcome),
//!     Err(e) if stdg_launcher::is_cancelled(&e) => println!("paused, install again to resume"),
//!     Err(e) => println!("{e:#}"),
//! }
//! for game in downloads::status()? {
//!     println!("{} {} in {}", game.game, game.version, game.dir.display());
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use stdg_core::{GameId, PartialGameConfig};
use stdg_download::lan::{Lan, LanConfig, LanSource, Shares};
use stdg_download::{Outcome, Progress, Remote, Source, installed};
use stdg_plan::expand_global;

use crate::defaults::load_global_defaults;
use crate::library::find_config;

const THREADS: usize = 8;

/// How often [`InstallEvent::Progress`] comes.
pub const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// `[download]` of `defaults/global.toml`, expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloads {
    /// The game server's URL, if set.
    pub server: Option<String>,
    /// CAs trusted for the game server on top of Mozilla's roots: `ca_file`,
    /// else `$STDG_SERVER_CA`.
    pub ca_file: Option<PathBuf>,
    /// The file keeping the download token.
    pub token_file: PathBuf,
    /// Installs go to `<dir>/<server id>/`.
    pub dir: PathBuf,
    /// LAN peers asked before the game server, when on.
    pub lan: Option<LanConfig>,
}

/// An installed game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledGame {
    /// The game's server id.
    pub game: String,
    /// Its version label.
    pub version: String,
    /// Bytes of its files.
    pub size: u64,
    /// Its folder.
    pub dir: PathBuf,
}

/// A game the token may download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerGame {
    /// The game's server id.
    pub game: String,
    /// Its latest version label.
    pub version: String,
    /// Bytes of its files.
    pub size: u64,
    /// Whether it is installed here.
    pub local: LocalState,
}

/// A server game on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalState {
    /// Not installed.
    Absent,
    /// The latest version is installed.
    Installed,
    /// An older version is installed.
    UpdateAvailable,
}

/// What an install reports while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallEvent {
    /// The install of `game` (a server id) starts.
    Started {
        /// The game's server id.
        game: String,
    },
    /// LAN peers cannot be asked; the game server alone is used.
    LanUnavailable(String),
    /// Bytes done so far, every [`PROGRESS_EVERY`].
    Progress(InstallProgress),
    /// The install of one game ended well (also returned by the call).
    Finished(InstallReport),
}

/// Where an install is at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallProgress {
    /// The game's server id.
    pub game: String,
    /// Bytes of the version (0 until known).
    pub total: u64,
    /// Bytes there: resumed, copied from the previous version, or downloaded.
    pub done: u64,
    /// Bytes downloaded by this install.
    pub downloaded: u64,
    /// Since the install started.
    pub elapsed: Duration,
}

impl InstallProgress {
    /// `done / total`, from 0 to 1; `None` while the total is unknown.
    pub fn fraction(&self) -> Option<f64> {
        #[expect(clippy::cast_precision_loss, reason = "a ratio")]
        (self.total > 0).then(|| (self.done as f64 / self.total as f64).clamp(0.0, 1.0))
    }

    /// Bytes downloaded per second so far.
    pub fn rate(&self) -> u64 {
        self.downloaded / self.elapsed.as_secs().max(1)
    }
}

/// What an install did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    /// The game's server id.
    pub game: String,
    /// Up to date, or the version installed.
    pub outcome: InstallOutcome,
    /// How long it took.
    pub elapsed: Duration,
    /// Bytes downloaded, LAN included.
    pub downloaded: u64,
    /// Of `downloaded`, bytes from LAN peers.
    pub from_lan: u64,
    /// Bytes already there: resumed, or copied from the previous version.
    pub reused: u64,
}

impl InstallReport {
    /// Bytes from the game server.
    pub fn from_server(&self) -> u64 {
        self.downloaded.saturating_sub(self.from_lan)
    }
}

/// How an install ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The latest version was already installed.
    UpToDate,
    /// This version is now installed and current.
    Installed {
        /// Its label.
        version: String,
    },
}

/// What [`uninstall`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uninstalled {
    /// The game's server id.
    pub game: String,
    /// It was installed and is gone; `false`: it was not installed.
    pub removed: bool,
}

impl Downloads {
    /// Reads `[download]` of `defaults/global.toml`.
    pub fn load() -> anyhow::Result<Self> {
        let global = load_global_defaults()?;
        let d = &global.download;
        let expand = |what: &str, value: &str| {
            expand_global(value, &global)
                .map_err(|e| anyhow::anyhow!("defaults/global.toml [download] {what}: {e}"))
        };
        Ok(Self {
            server: d
                .server
                .as_deref()
                .map(|s| expand("server", s))
                .transpose()?,
            ca_file: d
                .ca_file
                .as_deref()
                .map(|f| expand("ca_file", f).map(PathBuf::from))
                .transpose()?
                .or_else(stdg_net::server_ca_path),
            token_file: PathBuf::from(expand("token_file", &d.token_file)?),
            dir: PathBuf::from(expand("dir", &d.dir)?),
            lan: d.lan.enabled.then(|| LanConfig {
                port: d.lan.port,
                peers: d.lan.peers.clone(),
            }),
        })
    }

    /// The game server, with the kept token. Its URL must be `https://`
    /// ([`stdg_net::HttpPolicy::from_env`]); `ca_file` is trusted too.
    pub fn remote(&self) -> anyhow::Result<Remote> {
        let server = self
            .server
            .as_deref()
            .context("no game server: set `server` in [download] of defaults/global.toml")?;
        let server = stdg_net::ServerUrl::parse(server, stdg_net::HttpPolicy::from_env())
            .context("defaults/global.toml [download] server")?;
        let ca = match &self.ca_file {
            Some(path) => stdg_net::load_ca(path, "[download] ca_file (default $STDG_SERVER_CA)")?,
            None => Vec::new(),
        };
        let token = std::fs::read_to_string(&self.token_file).with_context(|| {
            format!(
                "no download token in {}; run `stdgames download token`",
                self.token_file.display()
            )
        })?;
        let agent = stdg_net::http_agent(stdg_download::TIMEOUT, &ca);
        Ok(Remote::with_agent(server.as_str(), &token, agent))
    }

    /// Keeps `token` (trimmed) in the token file, readable by this user only.
    pub fn set_token(&self, token: &str) -> anyhow::Result<&Path> {
        if token.trim().is_empty() {
            bail!("empty token");
        }
        save_private(&self.token_file, token.trim())?;
        Ok(&self.token_file)
    }

    /// The server ids of the installed games, sorted.
    pub fn installed_games(&self) -> anyhow::Result<Vec<String>> {
        let mut games = Vec::new();
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(games),
            Err(e) => return Err(e).context(self.dir.display().to_string()),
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

    /// The installed version of `game` (a server id), if any.
    pub fn installed(&self, game: &str) -> anyhow::Result<Option<InstalledGame>> {
        Ok(installed(&self.dir, game)?.map(|i| InstalledGame {
            game: game.to_string(),
            size: i.manifest.size(),
            version: i.manifest.version,
            dir: i.dir,
        }))
    }

    /// Every installed game, read one by one: one that cannot be read is an
    /// `Err` item and the others still come.
    pub fn status(
        &self,
    ) -> anyhow::Result<impl Iterator<Item = anyhow::Result<InstalledGame>> + '_> {
        Ok(self
            .installed_games()?
            .into_iter()
            .filter_map(|game| self.installed(&game).transpose()))
    }

    /// The games `remote` lets the token download (asked once), each with its
    /// state here, read one by one like [`Downloads::status`].
    pub fn server_games(
        &self,
        remote: &Remote,
    ) -> anyhow::Result<impl Iterator<Item = anyhow::Result<ServerGame>> + '_> {
        Ok(remote.games()?.into_iter().map(|(game, version, size)| {
            let local = match installed(&self.dir, &game)? {
                Some(i) if i.manifest.version == version => LocalState::Installed,
                Some(_) => LocalState::UpdateAvailable,
                None => LocalState::Absent,
            };
            Ok(ServerGame {
                game,
                version,
                size,
                local,
            })
        }))
    }

    /// Installs or updates `game` (a server id) from `remote`, through LAN
    /// peers when `[download.lan]` allows.
    ///
    /// `on_event` gets [`InstallEvent::Started`], then progress (from
    /// another thread), then [`InstallEvent::Finished`]. With `cancel` set
    /// the install stops soon with an error [`crate::is_cancelled`] tells, and
    /// the next install resumes it.
    pub fn install(
        &self,
        remote: &Remote,
        game: &str,
        on_event: impl Fn(InstallEvent) + Sync,
        cancel: &AtomicBool,
    ) -> anyhow::Result<InstallReport> {
        self.install_from(remote, game, THREADS, &on_event, cancel)
    }

    fn install_from<S: Source>(
        &self,
        source: &S,
        game: &str,
        threads: usize,
        on_event: &(impl Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<InstallReport> {
        on_event(InstallEvent::Started {
            game: game.to_string(),
        });
        let progress = Progress::default();
        let done = AtomicBool::new(false);
        let started = Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(PROGRESS_EVERY);
                    on_event(InstallEvent::Progress(InstallProgress {
                        game: game.to_string(),
                        total: progress.total.load(Ordering::Relaxed),
                        done: progress.done(),
                        downloaded: progress.downloaded.load(Ordering::Relaxed),
                        elapsed: started.elapsed(),
                    }));
                }
            });
            let result = self.fetch(source, game, threads, &progress, on_event, cancel);
            done.store(true, Ordering::Relaxed);
            result
        });
        let (outcome, from_lan) = result.with_context(|| format!("installing {game}"))?;
        let report = InstallReport {
            game: game.to_string(),
            outcome: match outcome {
                Outcome::UpToDate(_) => InstallOutcome::UpToDate,
                Outcome::Installed { version, .. } => InstallOutcome::Installed { version },
            },
            elapsed: started.elapsed(),
            downloaded: progress.downloaded.load(Ordering::Relaxed),
            from_lan,
            reused: progress.copied.load(Ordering::Relaxed)
                + progress.resumed.load(Ordering::Relaxed),
        };
        on_event(InstallEvent::Finished(report.clone()));
        Ok(report)
    }

    /// Installs through LAN peers when `[download.lan]` allows; returns the bytes they gave.
    fn fetch<S: Source>(
        &self,
        source: &S,
        game: &str,
        threads: usize,
        progress: &Progress,
        on_event: &(impl Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> Result<(Outcome, u64), stdg_download::Error> {
        let lan = self.lan.as_ref().and_then(|config| {
            Lan::start(config, Shares::default(), false)
                .inspect_err(|e| on_event(InstallEvent::LanUnavailable(e.to_string())))
                .ok()
        });
        let Some(lan) = lan else {
            return stdg_download::install_cancellable(
                &self.dir, game, source, threads, progress, cancel,
            )
            .map(|o| (o, 0));
        };
        let lan_source = LanSource::new(&lan, source);
        let outcome = stdg_download::install_cancellable(
            &self.dir,
            game,
            &lan_source as &dyn Source,
            threads,
            progress,
            cancel,
        )?;
        Ok((outcome, lan_source.from_lan.load(Ordering::Relaxed)))
    }

    /// Removes `game` (a server id); `false` if it was not installed.
    /// Refused while a launch runs it.
    pub fn uninstall(&self, game: &str) -> anyhow::Result<bool> {
        Ok(stdg_download::uninstall(&self.dir, game)?)
    }
}

/// The game server id of the game config `game_id`, if it has `install`.
pub fn install_id(game_id: &str) -> anyhow::Result<Option<String>> {
    let Some(path) = find_config(&GameId(game_id.to_string())) else {
        bail!("no config file found for `{game_id}`");
    };
    let raw = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let game: PartialGameConfig =
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    Ok(game.install.map(|i| i.game))
}

/// [`install_id`], an error when the config has no `install`.
pub fn require_install_id(game_id: &str) -> anyhow::Result<String> {
    install_id(game_id)?
        .with_context(|| format!("`{game_id}` has no `install = {{ game = \"...\" }}`"))
}

/// Keeps the download token, for later installs; returns the token file.
pub fn set_token(token: &str) -> anyhow::Result<PathBuf> {
    let downloads = Downloads::load()?;
    downloads.set_token(token).map(Path::to_path_buf)
}

/// The installed games; fails on the first one that cannot be read.
pub fn status() -> anyhow::Result<Vec<InstalledGame>> {
    Downloads::load()?.status()?.collect()
}

/// The games the token may download, and their state here (asks the server).
pub fn list() -> anyhow::Result<Vec<ServerGame>> {
    let downloads = Downloads::load()?;
    let remote = downloads.remote()?;
    downloads.server_games(&remote)?.collect()
}

/// Installs the game config `game_id`, or resumes its install; see
/// [`Downloads::install`] for `on_event` and `cancel`.
pub fn install(
    game_id: &str,
    on_event: impl Fn(InstallEvent) + Sync,
    cancel: &AtomicBool,
) -> anyhow::Result<InstallReport> {
    let game = require_install_id(game_id)?;
    let downloads = Downloads::load()?;
    let remote = downloads.remote()?;
    downloads.install(&remote, &game, on_event, cancel)
}

/// Updates the game config `game_id`, or every installed game, one after
/// the other; see [`Downloads::install`] for `on_event` and `cancel`.
pub fn update(
    game_id: Option<&str>,
    on_event: impl Fn(InstallEvent) + Sync,
    cancel: &AtomicBool,
) -> anyhow::Result<Vec<InstallReport>> {
    let downloads = Downloads::load()?;
    let games = match game_id {
        Some(id) => vec![require_install_id(id)?],
        None => downloads.installed_games()?,
    };
    let remote = downloads.remote()?;
    games
        .iter()
        .map(|game| downloads.install(&remote, game, &on_event, cancel))
        .collect()
}

/// Removes the installed game config `game_id`.
pub fn uninstall(game_id: &str) -> anyhow::Result<Uninstalled> {
    let game = require_install_id(game_id)?;
    let removed = Downloads::load()?.uninstall(&game)?;
    Ok(Uninstalled { game, removed })
}

fn save_private(path: &Path, text: &str) -> anyhow::Result<()> {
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use stdg_depot::{ChunkRef, Id};
    use stdg_download::GameIndex;

    use super::*;

    /// A game server in memory; sets `cancel_after.1` once `.0` chunks were sent.
    #[derive(Default)]
    struct Mem {
        latest: Mutex<Option<Id>>,
        manifests: Mutex<HashMap<Id, Vec<u8>>>,
        chunks: Mutex<HashMap<Id, Vec<u8>>>,
        sent: AtomicUsize,
        cancel_after: Option<(usize, &'static AtomicBool)>,
    }

    impl Mem {
        fn publish(&self, dir: &Path, version: &str) {
            let m = stdg_depot::scan(dir, "demo", version, 2, &|c, raw| {
                self.chunks.lock().expect("lock").insert(c.id, raw.to_vec());
                Ok(())
            })
            .expect("scan");
            let id = m.id();
            self.manifests
                .lock()
                .expect("lock")
                .insert(id, m.to_bytes());
            *self.latest.lock().expect("lock") = Some(id);
        }
    }

    impl Source for Mem {
        fn index(&self, game: &str) -> Result<GameIndex, stdg_download::Error> {
            let latest = self
                .latest
                .lock()
                .expect("lock")
                .ok_or(stdg_download::Error::NotFound(game.into()))?;
            Ok(GameIndex {
                latest,
                versions: vec![],
            })
        }
        fn manifest(&self, id: &Id) -> Result<Vec<u8>, stdg_download::Error> {
            Ok(self.manifests.lock().expect("lock")[id].clone())
        }
        fn chunk(&self, chunk: &ChunkRef) -> Result<Vec<u8>, stdg_download::Error> {
            let sent = self.sent.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some((after, cancel)) = self.cancel_after
                && sent >= after
            {
                cancel.store(true, Ordering::SeqCst);
            }
            Ok(self.chunks.lock().expect("lock")[&chunk.id].clone())
        }
    }

    /// 9 MB of noise: several chunks.
    fn game(root: &Path, version: &str) {
        std::fs::create_dir_all(root).expect("mkdir");
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let data: Vec<u8> = (0..9_000_000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect();
        std::fs::write(root.join("data.pak"), data).expect("write");
        std::fs::write(root.join("version.txt"), version).expect("write");
    }

    fn downloads(dir: &Path) -> Downloads {
        Downloads {
            server: None,
            ca_file: None,
            token_file: dir.join("private/token"),
            dir: dir.join("games"),
            lan: None,
        }
    }

    #[test]
    fn installs_report_their_progress_and_end() {
        let tmp = tempfile::tempdir().expect("tempdir");
        game(&tmp.path().join("src"), "1");
        let server = Mem::default();
        server.publish(&tmp.path().join("src"), "1.0");
        let d = downloads(tmp.path());
        assert!(d.status().expect("status").next().is_none(), "nothing yet");

        let events = Mutex::new(Vec::new());
        let never = AtomicBool::new(false);
        let report = d
            .install_from(
                &server,
                "demo",
                THREADS,
                &|e| events.lock().expect("lock").push(e),
                &never,
            )
            .expect("install");
        assert_eq!(
            report.outcome,
            InstallOutcome::Installed {
                version: "1.0".to_string()
            }
        );
        assert!(report.downloaded > 0);
        assert_eq!(report.from_server(), report.downloaded);
        let events = events.into_inner().expect("lock");
        assert_eq!(
            events.first(),
            Some(&InstallEvent::Started {
                game: "demo".to_string()
            })
        );
        assert_eq!(events.last(), Some(&InstallEvent::Finished(report.clone())));

        let installed: Vec<InstalledGame> = d
            .status()
            .expect("status")
            .collect::<anyhow::Result<_>>()
            .expect("rows");
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].game, "demo");
        assert_eq!(installed[0].version, "1.0");
        assert_eq!(installed[0].size, 9_000_001);
        assert!(installed[0].dir.join("data.pak").is_file());

        let again = d
            .install_from(&server, "demo", THREADS, &|_| {}, &never)
            .expect("again");
        assert_eq!(again.outcome, InstallOutcome::UpToDate);

        assert!(d.uninstall("demo").expect("uninstall"));
        assert!(!d.uninstall("demo").expect("uninstall"));
        assert_eq!(d.installed_games().expect("games"), Vec::<String>::new());
    }

    #[test]
    fn a_cancelled_install_is_resumed_by_the_next() {
        static CANCEL: AtomicBool = AtomicBool::new(false);
        let tmp = tempfile::tempdir().expect("tempdir");
        game(&tmp.path().join("src"), "1");
        let server = Mem {
            cancel_after: Some((1, &CANCEL)),
            ..Mem::default()
        };
        server.publish(&tmp.path().join("src"), "1.0");
        let total = server.chunks.lock().expect("lock").len();
        assert!(total > 1, "several chunks");
        let d = Downloads {
            lan: None,
            ..downloads(tmp.path())
        };

        let err = d
            .install_from(&server, "demo", 1, &|_| {}, &CANCEL)
            .expect_err("cancelled");
        assert!(crate::is_cancelled(&err), "{err:#}");
        assert_eq!(format!("{err:#}"), "installing demo: cancelled");
        assert!(d.installed("demo").expect("read").is_none());

        CANCEL.store(false, Ordering::SeqCst);
        let server = Mem {
            cancel_after: None,
            ..server
        };
        let before = server.sent.load(Ordering::SeqCst);
        let report = d
            .install_from(&server, "demo", 1, &|_| {}, &CANCEL)
            .expect("resumed");
        assert!(report.reused > 0, "what was written is kept");
        assert_eq!(server.sent.load(Ordering::SeqCst), total, "nothing twice");
        assert!(before < total);
        assert!(d.installed("demo").expect("read").is_some());
    }

    #[test]
    fn the_token_is_kept_private_and_never_empty() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().expect("tempdir");
        let d = downloads(tmp.path());
        assert_eq!(
            d.set_token("  \n").expect_err("empty").to_string(),
            "empty token"
        );
        let path = d.set_token(" secret\n").expect("saved");
        assert_eq!(std::fs::read_to_string(path).expect("read"), "secret");
        let mode = std::fs::metadata(path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let err = d.remote().expect_err("no server");
        assert!(err.to_string().starts_with("no game server"), "{err}");
        let with_server = Downloads {
            server: Some("https://games.example.org".to_string()),
            ..d.clone()
        };
        assert!(with_server.remote().is_ok());
        let plain = Downloads {
            server: Some("http://games.example.org".to_string()),
            ..d.clone()
        };
        let err = format!("{:#}", plain.remote().expect_err("plain http"));
        assert!(err.contains("STDG_ALLOW_HTTP=1"), "{err}");
        let bad_ca = Downloads {
            ca_file: Some(tmp.path().join("absent.crt")),
            ..with_server.clone()
        };
        let err = format!("{:#}", bad_ca.remote().expect_err("missing CA"));
        assert!(
            err.contains("ca_file") && err.contains("absent.crt"),
            "{err}"
        );
        std::fs::remove_file(&with_server.token_file).expect("rm");
        let err = with_server.remote().expect_err("no token");
        assert!(err.to_string().starts_with("no download token in"), "{err}");
    }

    #[test]
    fn progress_reads_as_a_fraction_and_a_rate() {
        let p = InstallProgress {
            game: "g".to_string(),
            total: 0,
            done: 0,
            downloaded: 3000,
            elapsed: Duration::from_millis(500),
        };
        assert_eq!(p.fraction(), None);
        assert_eq!(p.rate(), 3000);
        let p = InstallProgress {
            total: 200,
            done: 50,
            elapsed: Duration::from_secs(3),
            ..p
        };
        assert_eq!(p.fraction(), Some(0.25));
        assert_eq!(p.rate(), 1000);
    }
}

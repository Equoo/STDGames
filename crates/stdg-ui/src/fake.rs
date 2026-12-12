//! A stand-in runtime for the headless scenarios: what [`crate::backend::Api`]
//! does, kept in memory, with delays, progress, cancels, Steam login steps and
//! failures. It never touches the network, the saves, the clients, the
//! installs or the Steam login on disk.
//!
//! Scripted inputs:
//! - Steam login: the password `wrong` is refused, `limited` hits the rate
//!   limit. The account `approve` gets a phone approval (confirmed after a
//!   while), `email` an email code, `slow` an approval that never comes (it
//!   times out); any other a mobile app code, where `000000` is wrong.
//! - The download token `bad` is refused.
//! - A profile named `panic` makes the runtime panic: the UI must survive it.
//! - `push`: the game has no Steam Cloud.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};
use stdg_launcher::{
    Cancelled,
    clients::{ClientEvent, ClientState, ClientStatus, Ready, StopOutcome},
    downloads::{
        self, InstallEvent, InstallOutcome, InstallProgress, InstallReport, InstalledGame,
        LocalState, ServerGame, Uninstalled,
    },
    saves::{self, ProfileName},
    steam::{Direction, Guard, LoggedIn, Logout, Report, SteamAccount, SyncReport, SyncStep},
    storage::{StorageReport, Usage},
};

use crate::backend::{Login, LoginFailure, Runtime};

const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * MB;
/// The version every install gets.
const VERSION: &str = "1.0.4";
/// Bytes of an installed game, in tenths of a GB, after each install step.
const STEPS: [u64; 5] = [4, 11, 20, 29, 36];
const STEP: Duration = Duration::from_millis(500);
/// How long a fake login waits for its confirmation.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(3);
/// When a fake phone approval comes.
const APPROVED_AFTER: Duration = Duration::from_millis(1200);
const CLIENTS: [&str; 5] = ["eden", "legendary", "mgba", "retroarch", "steam"];

#[derive(Debug, Default)]
struct State {
    /// Server id → version.
    installed: BTreeMap<String, String>,
    /// Server id → steps a cancelled install did: the next one resumes there.
    partial: BTreeMap<String, usize>,
    /// Clients started.
    running: BTreeSet<String>,
    /// Game → its profiles and the current one.
    profiles: BTreeMap<String, (BTreeSet<String>, String)>,
    account: Option<String>,
    token: bool,
}

/// The fake runtime; its paths are under `root` (never written).
#[derive(Debug, Clone)]
pub struct Fake {
    root: PathBuf,
    state: Arc<Mutex<State>>,
}

impl Fake {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            state: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// The game's profiles, made on first use like a first launch would.
    fn with_profiles<T>(
        &self,
        game: &str,
        f: impl FnOnce(&mut (BTreeSet<String>, String)) -> T,
    ) -> T {
        let mut state = self.state();
        let profiles = state.profiles.entry(game.to_owned()).or_insert_with(|| {
            (
                ["default", "speedrun"].map(String::from).into(),
                "default".into(),
            )
        });
        f(profiles)
    }

    fn installing(
        &self,
        game_id: &str,
        on_event: &(dyn Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<InstallReport> {
        let game = downloads::require_install_id(game_id)?;
        let started = Instant::now();
        on_event(InstallEvent::Started { game: game.clone() });
        let total = STEPS[STEPS.len() - 1] * GB / 10;
        let first = self.state().partial.remove(&game).unwrap_or(0);
        let reused = first.checked_sub(1).map_or(0, |step| STEPS[step] * GB / 10);
        for (step, tenths) in STEPS.iter().enumerate().skip(first) {
            let done = tenths * GB / 10;
            on_event(InstallEvent::Progress(InstallProgress {
                game: game.clone(),
                total,
                done,
                downloaded: done - reused,
                elapsed: started.elapsed(),
            }));
            if let Err(error) = pause(STEP, cancel) {
                self.state().partial.insert(game.clone(), step);
                return Err(error).with_context(|| format!("installing {game}"));
            }
        }
        self.state()
            .installed
            .insert(game.clone(), VERSION.to_owned());
        let report = InstallReport {
            game,
            outcome: InstallOutcome::Installed {
                version: VERSION.into(),
            },
            elapsed: started.elapsed(),
            downloaded: total - reused,
            from_lan: 0,
            reused,
        };
        on_event(InstallEvent::Finished(report.clone()));
        Ok(report)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sleeps `duration`, or fails with [`Cancelled`] as soon as `cancel` is set.
fn pause(duration: Duration, cancel: &AtomicBool) -> anyhow::Result<()> {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

impl Runtime for Fake {
    fn storage_report(&self) -> anyhow::Result<StorageReport> {
        let storage = |name: &str, path: PathBuf, size: u64| stdg_launcher::storage::Storage {
            name: name.into(),
            candidates: vec![path.display().to_string()],
            usage: Some(Usage { path, size }),
            warn_above_mb: None,
        };
        Ok(StorageReport {
            storages: vec![
                storage("data", self.root.join("data"), 124 * MB / 10),
                storage("scratch", "/tmp/stdgames-stub".into(), 0),
                storage("shared", self.root.join("shared"), 41 * GB),
            ],
            others: Vec::new(),
        })
    }

    fn client_status(&self) -> Vec<ClientStatus> {
        let state = self.state();
        CLIENTS
            .iter()
            .map(|id| {
                let running = state.running.contains(*id);
                ClientStatus {
                    id: (*id).into(),
                    state: match (*id, running) {
                        ("steam", _) => ClientState::ReadyExternal,
                        (_, true) => ClientState::Ready,
                        (_, false) => ClientState::Stopped,
                    },
                    pids: if running { vec![4242] } else { Vec::new() },
                    log: None,
                    interactive: *id == "legendary",
                }
            })
            .collect()
    }

    fn client_ensure(
        &self,
        id: &str,
        _bin: &Path,
        on_event: &dyn Fn(ClientEvent),
        cancel: &AtomicBool,
    ) -> anyhow::Result<Ready> {
        if !CLIENTS.contains(&id) {
            bail!("no client config `{id}`");
        }
        if id == "steam" {
            return Ok(Ready::External);
        }
        on_event(ClientEvent::Starting {
            id: id.into(),
            log: self.root.join(format!("clients/{id}.log")),
        });
        on_event(ClientEvent::Waiting {
            id: id.into(),
            timeout: Duration::from_secs(60),
        });
        pause(Duration::from_millis(400), cancel)?;
        self.state().running.insert(id.into());
        Ok(Ready::Managed)
    }

    fn client_stop(
        &self,
        id: &str,
        _on_event: &dyn Fn(ClientEvent),
    ) -> anyhow::Result<StopOutcome> {
        if id == "steam" {
            return Ok(StopOutcome::External);
        }
        sleep(300);
        Ok(if self.state().running.remove(id) {
            StopOutcome::Stopped
        } else {
            StopOutcome::NotRunning
        })
    }

    fn installed_games(&self) -> anyhow::Result<Vec<InstalledGame>> {
        Ok(self
            .state()
            .installed
            .iter()
            .map(|(game, version)| InstalledGame {
                game: game.clone(),
                version: version.clone(),
                size: 36 * GB / 10,
                dir: PathBuf::from("/stub/games").join(game),
            })
            .collect())
    }

    fn server_games(&self) -> anyhow::Result<Vec<ServerGame>> {
        sleep(500);
        let state = self.state();
        Ok([
            ("balatro", VERSION, 36 * GB / 10),
            ("factorio", "2.0.15", 11 * GB / 10),
            ("valheim", "0.219.16", 14 * GB / 10),
        ]
        .into_iter()
        .map(|(game, version, size)| ServerGame {
            game: game.into(),
            version: version.into(),
            size,
            local: match state.installed.get(game) {
                Some(v) if v == version => LocalState::Installed,
                Some(_) => LocalState::UpdateAvailable,
                None => LocalState::Absent,
            },
        })
        .collect())
    }

    fn set_token(&self, token: &str) -> anyhow::Result<PathBuf> {
        sleep(200);
        if token == "bad" {
            bail!("the game server refused the token: 401 Unauthorized");
        }
        self.state().token = true;
        Ok(self.root.join("download-token"))
    }

    fn install(
        &self,
        game: &str,
        on_event: &(dyn Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<InstallReport> {
        self.installing(game, on_event, cancel)
    }

    fn update(
        &self,
        game: &str,
        on_event: &(dyn Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<Vec<InstallReport>> {
        let server_id = downloads::require_install_id(game)?;
        if self.state().installed.get(&server_id).map(String::as_str) == Some(VERSION) {
            let report = InstallReport {
                game: server_id,
                outcome: InstallOutcome::UpToDate,
                elapsed: Duration::from_millis(80),
                downloaded: 0,
                from_lan: 0,
                reused: 0,
            };
            sleep(300);
            on_event(InstallEvent::Finished(report.clone()));
            return Ok(vec![report]);
        }
        Ok(vec![self.installing(game, on_event, cancel)?])
    }

    fn uninstall(&self, game: &str) -> anyhow::Result<Uninstalled> {
        let game = downloads::require_install_id(game)?;
        sleep(300);
        let removed = self.state().installed.remove(&game).is_some();
        Ok(Uninstalled { game, removed })
    }

    fn profiles(&self, game: &str) -> anyhow::Result<Vec<saves::Profile>> {
        self.with_profiles(game, |(names, current)| {
            names
                .iter()
                .map(|name| {
                    Ok(saves::Profile {
                        name: name.parse()?,
                        size: name.len() as u64 * 137 * 1024,
                        current: name == current,
                    })
                })
                .collect()
        })
    }

    fn create_profile(&self, game: &str, name: &str, from: Option<&str>) -> anyhow::Result<()> {
        sleep(300);
        assert!(name != "panic", "fake runtime: a profile named `panic`");
        let name: ProfileName = name.parse()?;
        self.with_profiles(game, |(names, _)| {
            if let Some(from) = from
                && !names.contains(from)
            {
                bail!("no profile `{from}`");
            }
            if !names.insert(name.to_string()) {
                bail!("profile `{name}` already exists");
            }
            Ok(())
        })
    }

    fn set_current_profile(&self, game: &str, name: &str) -> anyhow::Result<()> {
        sleep(200);
        self.with_profiles(game, |(names, current)| {
            if !names.contains(name) {
                bail!("no profile `{name}`");
            }
            name.clone_into(current);
            Ok(())
        })
    }

    fn steam_account(&self) -> anyhow::Result<Option<SteamAccount>> {
        Ok(self.state().account.clone().map(|account| SteamAccount {
            account,
            steamid: 76_561_190_000_000_000,
        }))
    }

    fn begin_login(&self, account: &str, password: &str) -> Result<Arc<dyn Login>, LoginFailure> {
        sleep(200);
        let refused = |result: &str| {
            format!("IAuthenticationService/BeginAuthSessionViaCredentials: {result}")
        };
        match password {
            "wrong" => return Err(LoginFailure::WrongPassword(refused("InvalidPassword (5)"))),
            "limited" => {
                return Err(LoginFailure::RateLimited(refused("RateLimitExceeded (84)")));
            }
            _ => {}
        }
        let guard = match account {
            "approve" | "slow" => Guard::Approve,
            "email" => Guard::EmailCode,
            _ => Guard::DeviceCode { or_approve: true },
        };
        Ok(Arc::new(FakeLogin {
            fake: self.clone(),
            account: account.into(),
            guard,
            started: Instant::now(),
            confirmed: AtomicBool::new(false),
        }))
    }

    fn logout(&self) -> anyhow::Result<Logout> {
        sleep(150);
        Ok(match self.state().account.take() {
            Some(_) => Logout::Removed(self.root.join("steam-cloud/login.json")),
            None => Logout::NotLoggedIn,
        })
    }

    fn sync(
        &self,
        game: &str,
        _mode: &str,
        profile: Option<String>,
        direction: Direction,
        on_step: &dyn Fn(SyncStep),
        cancel: &AtomicBool,
    ) -> anyhow::Result<SyncReport> {
        on_step(SyncStep::Planning);
        pause(Duration::from_millis(250), cancel)?;
        let profile = match profile {
            Some(name) => name,
            None => self.with_profiles(game, |(_, current)| current.clone()),
        };
        on_step(SyncStep::Exchanging);
        sleep(250);
        if direction == Direction::Push {
            bail!("Steam Cloud: app {game} has no Steam Cloud");
        }
        Ok(SyncReport {
            game: game.into(),
            profile: profile.parse()?,
            report: Report {
                downloaded: 3,
                ..Report::default()
            },
        })
    }
}

/// A fake login: see the module's scripted inputs.
#[derive(Debug)]
struct FakeLogin {
    fake: Fake,
    account: String,
    guard: Guard,
    started: Instant,
    confirmed: AtomicBool,
}

impl Login for FakeLogin {
    fn guard(&self) -> Guard {
        self.guard
    }

    fn submit_code(&self, code: &str) -> Result<(), LoginFailure> {
        sleep(300);
        if code == "000000" {
            return Err(LoginFailure::WrongCode(
                "IAuthenticationService/UpdateAuthSessionWithSteamGuardCode: TwoFactorCodeMismatch (88)"
                    .into(),
            ));
        }
        self.confirmed.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn wait(&self, cancel: &AtomicBool) -> Result<LoggedIn, LoginFailure> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(LoginFailure::Cancelled);
            }
            let elapsed = self.started.elapsed();
            let approved = self.account == "approve" && elapsed >= APPROVED_AFTER;
            if self.confirmed.load(Ordering::Relaxed) || approved {
                self.fake.state().account = Some(self.account.clone());
                return Ok(LoggedIn {
                    account: self.account.clone(),
                    steamid: 76_561_190_000_000_000,
                    path: self.fake.root.join("steam-cloud/login.json"),
                });
            }
            if elapsed >= LOGIN_TIMEOUT {
                return Err(LoginFailure::TimedOut);
            }
            sleep(50);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> Fake {
        Fake::new(Path::new("/nonexistent/fake"))
    }

    #[test]
    fn logins_go_through_the_steps_a_ui_shows() {
        let fake = fake();
        let failure = |account: &str, password: &str| fake.begin_login(account, password).err();
        assert!(matches!(
            failure("player", "wrong"),
            Some(LoginFailure::WrongPassword(_))
        ));
        assert!(matches!(
            failure("player", "limited"),
            Some(LoginFailure::RateLimited(_))
        ));
        let Ok(flow) = fake.begin_login("player", "hunter2") else {
            unreachable!("the right password")
        };
        assert_eq!(flow.guard(), Guard::DeviceCode { or_approve: true });
        assert!(matches!(
            flow.submit_code("000000"),
            Err(LoginFailure::WrongCode(_))
        ));
        assert_eq!(flow.submit_code("123456"), Ok(()));
        let never = AtomicBool::new(false);
        assert_eq!(
            flow.wait(&never).map(|l| l.account).ok(),
            Some("player".into())
        );
        assert_eq!(
            fake.steam_account().ok().flatten().map(|a| a.account),
            Some("player".into())
        );
        let Ok(flow) = fake.begin_login("email", "hunter2") else {
            unreachable!("the right password")
        };
        assert_eq!(flow.guard(), Guard::EmailCode);
        assert_eq!(
            flow.wait(&AtomicBool::new(true)).err(),
            Some(LoginFailure::Cancelled)
        );
    }

    #[test]
    fn a_sync_cancels_until_it_exchanges() {
        let fake = fake();
        let steps = Mutex::new(Vec::new());
        let cancelled = fake.sync(
            "balatro",
            "steam",
            None,
            Direction::Pull,
            &|step| lock(&steps).push(step),
            &AtomicBool::new(true),
        );
        assert!(cancelled.is_err_and(|e| stdg_launcher::is_cancelled(&e)));
        assert_eq!(*lock(&steps), [SyncStep::Planning]);
        let pulled = fake.sync(
            "balatro",
            "steam",
            None,
            Direction::Pull,
            &|step| lock(&steps).push(step),
            &AtomicBool::new(false),
        );
        assert_eq!(
            pulled.map(|r| r.profile.to_string()).ok(),
            Some("default".into())
        );
        assert_eq!(lock(&steps).last(), Some(&SyncStep::Exchanging));
    }

    #[test]
    fn profiles_start_as_a_first_launch_makes_them() {
        let fake = fake();
        let names = |fake: &Fake| -> Vec<(String, bool)> {
            fake.profiles("balatro")
                .unwrap_or_default()
                .into_iter()
                .map(|p| (p.name.to_string(), p.current))
                .collect()
        };
        assert_eq!(
            names(&fake),
            [("default".into(), true), ("speedrun".into(), false)]
        );
        assert!(
            fake.create_profile("balatro", "coop", Some("default"))
                .is_ok()
        );
        assert!(fake.create_profile("balatro", "coop", None).is_err());
        assert!(fake.set_current_profile("balatro", "coop").is_ok());
        assert_eq!(names(&fake)[0], ("coop".into(), true));
    }
}

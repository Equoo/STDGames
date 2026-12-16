//! The runtime behind the UI's actions, as a trait: [`Api`] calls the
//! `stdg-launcher` library, the headless scenarios swap in
//! [`crate::fake::Fake`]. Launches are not here: `stdgames run` stays a
//! subprocess ([`crate::runtime`]), as the library asks.
//!
//! Every method blocks: [`crate::actions`] calls them on worker threads.

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
};

use stdg_launcher::{
    clients::{self, ClientEvent, ClientStatus, DEFAULT_MODE, Ready, StopOutcome},
    downloads::{self, InstallEvent, InstallReport, InstalledGame, ServerGame, Uninstalled},
    saves,
    steam::{
        self, Direction, Guard, LOGIN_TIMEOUT, LoggedIn, LoginError, LoginFlow, Logout,
        SteamAccount, SyncReport, SyncStep,
    },
    storage::{self, StorageReport},
};

/// What the UI asks of the runtime. Clients are in their default mode.
pub trait Runtime: Send + Sync {
    /// `storage::report`.
    fn storage_report(&self) -> anyhow::Result<StorageReport>;
    /// `clients::status` of every client.
    fn client_status(&self) -> Vec<ClientStatus>;
    /// `clients::ensure`, the client run by `bin`.
    fn client_ensure(
        &self,
        id: &str,
        bin: &Path,
        on_event: &dyn Fn(ClientEvent),
        cancel: &AtomicBool,
    ) -> anyhow::Result<Ready>;
    /// `clients::stop`.
    fn client_stop(&self, id: &str, on_event: &dyn Fn(ClientEvent)) -> anyhow::Result<StopOutcome>;
    /// `downloads::status`.
    fn installed_games(&self) -> anyhow::Result<Vec<InstalledGame>>;
    /// `downloads::list` (asks the game server).
    fn server_games(&self) -> anyhow::Result<Vec<ServerGame>>;
    /// `downloads::install` of the game config `game`.
    fn install(
        &self,
        game: &str,
        on_event: &(dyn Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<InstallReport>;
    /// `downloads::update` of the game config `game`.
    fn update(
        &self,
        game: &str,
        on_event: &(dyn Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<Vec<InstallReport>>;
    /// `Downloads::preload`: the default packages, ahead of the first
    /// launch. Returns how many were installed or updated.
    fn preload(&self, cancel: &AtomicBool) -> anyhow::Result<usize>;
    /// `downloads::uninstall`.
    fn uninstall(&self, game: &str) -> anyhow::Result<Uninstalled>;
    /// `saves::list`.
    fn profiles(&self, game: &str) -> anyhow::Result<Vec<saves::Profile>>;
    /// `saves::create`.
    fn create_profile(&self, game: &str, name: &str, from: Option<&str>) -> anyhow::Result<()>;
    /// `saves::set_current`.
    fn set_current_profile(&self, game: &str, name: &str) -> anyhow::Result<()>;
    /// `steam::account`.
    fn steam_account(&self) -> anyhow::Result<Option<SteamAccount>>;
    /// `steam::begin_login`.
    fn begin_login(&self, account: &str, password: &str) -> Result<Arc<dyn Login>, LoginFailure>;
    /// `steam::logout`.
    fn logout(&self) -> anyhow::Result<Logout>;
    /// `steam::sync`.
    fn sync(
        &self,
        game: &str,
        mode: &str,
        profile: Option<String>,
        direction: Direction,
        on_step: &dyn Fn(SyncStep),
        cancel: &AtomicBool,
    ) -> anyhow::Result<SyncReport>;
}

/// A Steam login waiting for its Steam Guard confirmation (`steam::LoginFlow`):
/// one thread may wait while another submits a code.
pub trait Login: Send + Sync {
    /// What Steam asks for.
    fn guard(&self) -> Guard;
    /// Sends the Steam Guard code; [`LoginFailure::WrongCode`] lets another be sent.
    fn submit_code(&self, code: &str) -> Result<(), LoginFailure>;
    /// Until the login is confirmed (then kept), it times out, or `cancel` is set.
    fn wait(&self, cancel: &AtomicBool) -> Result<LoggedIn, LoginFailure>;
}

/// A failed login step (`steam::LoginError`), as the dialog tells them apart.
/// The texts are Steam's own, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginFailure {
    WrongPassword(String),
    /// Another code may be sent.
    WrongCode(String),
    RateLimited(String),
    TimedOut,
    Cancelled,
    Other(String),
}

impl LoginFailure {
    /// What the login dialog says.
    pub fn message(&self) -> String {
        match self {
            Self::WrongPassword(_) => "Steam refused the account name or the password.".into(),
            Self::WrongCode(_) => "Steam refused the code: check it and enter it again.".into(),
            Self::RateLimited(_) => {
                "Too many attempts: wait a few minutes before trying again.".into()
            }
            Self::TimedOut => "The login was not confirmed in time.".into(),
            Self::Cancelled => "Cancelled.".into(),
            Self::Other(text) => text.clone(),
        }
    }

    /// What the log says.
    pub fn detail(&self) -> String {
        match self {
            Self::WrongPassword(text)
            | Self::WrongCode(text)
            | Self::RateLimited(text)
            | Self::Other(text) => text.clone(),
            Self::TimedOut => "the login was not confirmed in time".into(),
            Self::Cancelled => "cancelled".into(),
        }
    }
}

impl From<LoginError> for LoginFailure {
    fn from(error: LoginError) -> Self {
        match error {
            LoginError::WrongPassword(e) => Self::WrongPassword(e.to_string()),
            LoginError::WrongCode(e) => Self::WrongCode(e.to_string()),
            LoginError::RateLimited(e) => Self::RateLimited(e.to_string()),
            LoginError::TimedOut => Self::TimedOut,
            LoginError::Cancelled => Self::Cancelled,
            // `Steam`, `Other` and whatever comes later: their text, causes included.
            other => Self::Other(format!("{other:#}")),
        }
    }
}

/// The real runtime: the `stdg-launcher` API.
#[derive(Debug, Clone, Copy, Default)]
pub struct Api;

impl Runtime for Api {
    fn storage_report(&self) -> anyhow::Result<StorageReport> {
        storage::report()
    }

    fn client_status(&self) -> Vec<ClientStatus> {
        clients::status(None, DEFAULT_MODE)
    }

    fn client_ensure(
        &self,
        id: &str,
        bin: &Path,
        on_event: &dyn Fn(ClientEvent),
        cancel: &AtomicBool,
    ) -> anyhow::Result<Ready> {
        clients::ensure(id, DEFAULT_MODE, Some(bin), on_event, cancel)
    }

    fn client_stop(&self, id: &str, on_event: &dyn Fn(ClientEvent)) -> anyhow::Result<StopOutcome> {
        clients::stop(id, DEFAULT_MODE, on_event)
    }

    fn installed_games(&self) -> anyhow::Result<Vec<InstalledGame>> {
        downloads::status()
    }

    fn server_games(&self) -> anyhow::Result<Vec<ServerGame>> {
        downloads::list()
    }

    fn install(
        &self,
        game: &str,
        on_event: &(dyn Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<InstallReport> {
        downloads::install(game, on_event, cancel)
    }

    fn update(
        &self,
        game: &str,
        on_event: &(dyn Fn(InstallEvent) + Sync),
        cancel: &AtomicBool,
    ) -> anyhow::Result<Vec<InstallReport>> {
        downloads::update(Some(game), on_event, cancel)
    }

    fn preload(&self, cancel: &AtomicBool) -> anyhow::Result<usize> {
        let reports = downloads::Downloads::load()?.preload(|_| {}, cancel)?;
        let new = |r: &&InstallReport| r.outcome != downloads::InstallOutcome::UpToDate;
        Ok(reports.iter().filter(new).count())
    }

    fn uninstall(&self, game: &str) -> anyhow::Result<Uninstalled> {
        downloads::uninstall(game)
    }

    fn profiles(&self, game: &str) -> anyhow::Result<Vec<saves::Profile>> {
        saves::list(game)
    }

    fn create_profile(&self, game: &str, name: &str, from: Option<&str>) -> anyhow::Result<()> {
        saves::create(game, name, from)
    }

    fn set_current_profile(&self, game: &str, name: &str) -> anyhow::Result<()> {
        saves::set_current(game, name)
    }

    fn steam_account(&self) -> anyhow::Result<Option<SteamAccount>> {
        steam::account()
    }

    fn begin_login(&self, account: &str, password: &str) -> Result<Arc<dyn Login>, LoginFailure> {
        Ok(Arc::new(steam::begin_login(account, password)?))
    }

    fn logout(&self) -> anyhow::Result<Logout> {
        steam::logout()
    }

    fn sync(
        &self,
        game: &str,
        mode: &str,
        profile: Option<String>,
        direction: Direction,
        on_step: &dyn Fn(SyncStep),
        cancel: &AtomicBool,
    ) -> anyhow::Result<SyncReport> {
        steam::sync(game, mode, profile, direction, on_step, cancel)
    }
}

impl Login for LoginFlow {
    fn guard(&self) -> Guard {
        LoginFlow::guard(self)
    }

    fn submit_code(&self, code: &str) -> Result<(), LoginFailure> {
        Ok(LoginFlow::submit_code(self, code)?)
    }

    fn wait(&self, cancel: &AtomicBool) -> Result<LoggedIn, LoginFailure> {
        Ok(LoginFlow::wait(self, LOGIN_TIMEOUT, cancel)?)
    }
}

static CURRENT: Mutex<Option<Arc<dyn Runtime>>> = Mutex::new(None);

/// Replaces the runtime the next [`crate::actions::install`] uses.
pub fn set(runtime: Arc<dyn Runtime>) {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(runtime);
}

/// The runtime set with [`set`], else [`Api`].
pub fn current() -> Arc<dyn Runtime> {
    CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(|| Arc::new(Api))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_errors_keep_their_kind() {
        assert_eq!(
            LoginFailure::from(LoginError::TimedOut),
            LoginFailure::TimedOut
        );
        assert_eq!(
            LoginFailure::from(LoginError::Cancelled),
            LoginFailure::Cancelled
        );
        let other = LoginFailure::from(LoginError::Other(
            anyhow::anyhow!("no data home").context("keeping the login"),
        ));
        assert_eq!(
            other,
            LoginFailure::Other("keeping the login: no data home".into())
        );
        assert!(
            LoginFailure::WrongCode(String::new())
                .message()
                .contains("code")
        );
    }

    /// The read-only calls against this machine's runtime, from the
    /// workspace root (where the configs are):
    /// `cargo test -p stdg-ui real_read_only -- --ignored --nocapture`.
    /// Never install, login, sync, start or stop: those stay untested here.
    #[test]
    #[ignore = "reads the user's real runtime state"]
    fn real_read_only_calls() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert!(std::env::set_current_dir(root).is_ok());
        let api = Api;
        match api.storage_report() {
            Ok(report) => {
                for s in &report.storages {
                    let (text, missing) = report.expand(&format!("${{storage.{}}}/x", s.name));
                    println!("storage {}: {:?} -> {text} {missing:?}", s.name, s.usage);
                }
                println!("others: {:?}", report.others);
            }
            Err(e) => println!("storage::report: {e:#}"),
        }
        for c in api.client_status() {
            println!(
                "client {}: {} (interactive {}, pids {:?})",
                c.id, c.state, c.interactive, c.pids
            );
        }
        println!(
            "downloads::status: {:?}",
            api.installed_games().map_err(|e| format!("{e:#}"))
        );
        for game in ["balatro", "noita"] {
            println!(
                "saves::list({game}): {:?}",
                api.profiles(game).map_err(|e| format!("{e:#}"))
            );
        }
        println!(
            "steam::account: {:?}",
            api.steam_account()
                .map(|a| a.map(|a| a.account))
                .map_err(|e| format!("{e:#}"))
        );
    }
}

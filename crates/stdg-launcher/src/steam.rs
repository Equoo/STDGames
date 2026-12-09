//! Steam: the login Steam Cloud uses, and syncing a game's saves with its
//! Steam Cloud by hand.
//!
//! The login is kept in `<data home>/stdgames/steam-cloud/login.json`
//! (readable by the user only). Logging in is step-wise, for a UI to drive:
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//! use stdg_launcher::steam::{self, Guard, LOGIN_TIMEOUT};
//!
//! # fn ask_code() -> String { String::new() }
//! let flow = steam::begin_login("account", "password")?;
//! match flow.guard() {
//!     Guard::DeviceCode { .. } | Guard::EmailCode => flow.submit_code(&ask_code())?,
//!     Guard::Approve | Guard::None => {} // approve on the phone, or nothing
//! }
//! let logged_in = flow.wait(LOGIN_TIMEOUT, &AtomicBool::new(false))?;
//! println!("logged in as {}", logged_in.account);
//! # Ok::<(), steam::LoginError>(())
//! ```
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//! use stdg_launcher::steam::{self, Direction};
//!
//! if let Some(account) = steam::account()? {
//!     println!("logged in as {}", account.account);
//!     let cancel = AtomicBool::new(false);
//!     let synced = steam::sync("repo", "steam", None, Direction::Pull, |_| {}, &cancel)?;
//!     println!("{} ({}): {}", synced.game, synced.profile, synced.report);
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use stdg_core::{LaunchCtx, RunKind};
use stdg_saves::{CloudFiles, GameSaves, Os, PathContext, ProfileName, save_dirs};
pub use stdg_steamcloud::{Direction, Guard, Listing, RemoteFile, Report};
use stdg_steamcloud::{Login, PendingLogin, Session, SteamCloud};

use crate::Cancelled;
use crate::paths::{saves_store, steam_login};
use crate::plan::load_plan;

/// How long [`LoginFlow::wait`] waits in the CLI for the Steam Guard confirmation.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(180);

/// A Steam account, without its login token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamAccount {
    /// The account name.
    pub account: String,
    /// Its `SteamID`.
    pub steamid: u64,
}

/// The kept Steam login's account, `None` when not logged in.
pub fn account() -> anyhow::Result<Option<SteamAccount>> {
    Ok(Login::load(&steam_login()?)?.map(|login| SteamAccount {
        account: login.account,
        steamid: login.steamid,
    }))
}

/// What [`logout`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Logout {
    /// The kept login, removed.
    Removed(PathBuf),
    /// There was none.
    NotLoggedIn,
}

/// Forgets the kept Steam login.
pub fn logout() -> anyhow::Result<Logout> {
    let path = steam_login()?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(Logout::Removed(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Logout::NotLoggedIn),
        Err(e) => Err(e).context(format!("removing {}", path.display())),
    }
}

/// A failed login step. Each shows as Steam's own error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoginError {
    /// Steam refused the account name and password.
    #[error(transparent)]
    WrongPassword(stdg_steamcloud::Error),
    /// Steam refused the Steam Guard code; another may be submitted.
    #[error(transparent)]
    WrongCode(stdg_steamcloud::Error),
    /// Too many attempts: wait before trying again.
    #[error(transparent)]
    RateLimited(stdg_steamcloud::Error),
    /// The login was not confirmed in the time given.
    #[error("Steam login: the login was not confirmed in time")]
    TimedOut,
    /// Stopped through the cancel flag.
    #[error("cancelled")]
    Cancelled,
    /// Steam failed otherwise, or the login could not be kept.
    #[error(transparent)]
    Steam(stdg_steamcloud::Error),
    /// No place to keep the login.
    #[error(transparent)]
    Other(anyhow::Error),
}

/// Steam's `EResult` codes the login steps tell apart.
const INVALID_PASSWORD: u64 = 5;
const INVALID_LOGIN_AUTH_CODE: u64 = 65;
const RATE_LIMIT_EXCEEDED: u64 = 84;
const TWO_FACTOR_CODE_MISMATCH: u64 = 88;

/// The `EResult` of a refused call: `Name (5)` or `EResult 5`.
fn eresult(error: &stdg_steamcloud::Error) -> Option<u64> {
    let stdg_steamcloud::Error::Call { result, .. } = error else {
        return None;
    };
    let code = match result.strip_prefix("EResult ") {
        Some(code) => code,
        None => result.rsplit_once('(')?.1.strip_suffix(')')?,
    };
    code.trim().parse().ok()
}

/// Sorts a Steam error of a login step; `wrong` lists the codes meaning a wrong input.
fn classify(
    error: stdg_steamcloud::Error,
    wrong: &[u64],
    as_wrong: fn(stdg_steamcloud::Error) -> LoginError,
) -> LoginError {
    match eresult(&error) {
        Some(RATE_LIMIT_EXCEEDED) => LoginError::RateLimited(error),
        Some(code) if wrong.contains(&code) => as_wrong(error),
        _ => LoginError::Steam(error),
    }
}

/// A new Steam login: kept once [`LoginFlow::poll`] or [`LoginFlow::wait`]
/// sees it confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedIn {
    /// The account name, as Steam spells it.
    pub account: String,
    /// Its `SteamID`.
    pub steamid: u64,
    /// Where the login is kept.
    pub path: PathBuf,
}

/// A login waiting for its Steam Guard confirmation.
///
/// Its methods take `&self`: a UI may wait on one thread and submit a code
/// from another.
#[derive(Debug)]
pub struct LoginFlow {
    pending: PendingLogin,
}

/// Starts logging in with an account name and password (sent encrypted to
/// Steam, not kept). Then see [`LoginFlow::guard`] for what Steam asks.
pub fn begin_login(account: &str, password: &str) -> Result<LoginFlow, LoginError> {
    let pending = stdg_steamcloud::begin_login(account, password)
        .map_err(|e| classify(e, &[INVALID_PASSWORD], LoginError::WrongPassword))?;
    Ok(LoginFlow { pending })
}

impl LoginFlow {
    /// How Steam wants the login confirmed: a code to [`LoginFlow::submit_code`]
    /// (from the mobile app, or by email), an approval on the phone, or nothing.
    pub fn guard(&self) -> Guard {
        self.pending.guard
    }

    /// Sends the Steam Guard code. A wrong one is [`LoginError::WrongCode`],
    /// and another may be sent.
    pub fn submit_code(&self, code: &str) -> Result<(), LoginError> {
        self.pending.submit_code(code).map_err(|e| {
            classify(
                e,
                &[INVALID_LOGIN_AUTH_CODE, TWO_FACTOR_CODE_MISMATCH],
                LoginError::WrongCode,
            )
        })
    }

    /// Asks Steam once whether the login is confirmed; keeps it when it is.
    pub fn poll(&self) -> Result<Option<LoggedIn>, LoginError> {
        let Some(login) = self
            .pending
            .poll()
            .map_err(|e| classify(e, &[], LoginError::Steam))?
        else {
            return Ok(None);
        };
        let path = steam_login().map_err(LoginError::Other)?;
        login.save(&path).map_err(LoginError::Steam)?;
        Ok(Some(LoggedIn {
            account: login.account,
            steamid: login.steamid,
            path,
        }))
    }

    /// Polls as often as Steam asks until the login is confirmed (then kept),
    /// `timeout` passes, or `cancel` is set.
    pub fn wait(&self, timeout: Duration, cancel: &AtomicBool) -> Result<LoggedIn, LoginError> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if cancel.load(Ordering::Relaxed) {
                return Err(LoginError::Cancelled);
            }
            if let Some(logged_in) = self.poll()? {
                return Ok(logged_in);
            }
            crate::sleep_unless_cancelled(self.pending.interval(), cancel)
                .map_err(|Cancelled| LoginError::Cancelled)?;
        }
        Err(LoginError::TimedOut)
    }
}

/// A game's Steam Cloud files (`app` is its Steam app id).
pub fn cloud_files(app: u32) -> anyhow::Result<Listing> {
    let login = Login::load(&steam_login()?)?.ok_or(stdg_steamcloud::Error::NotLoggedIn)?;
    Ok(Session::open(&login)?.list(app)?)
}

/// Where a [`sync`] is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncStep {
    /// Finding the save dirs a launch of the game would bind.
    Planning,
    /// Exchanging files with Steam; no longer cancellable.
    Exchanging,
}

/// What [`sync`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// The game's config id.
    pub game: String,
    /// The profile synced.
    pub profile: ProfileName,
    /// The files moved, and the cloud files outside this launch's save dirs.
    pub report: Report,
}

/// Brings a game's Steam Cloud changes into its save profile
/// ([`Direction::Pull`]), or sends the profile's changes ([`Direction::Push`]),
/// with the save dirs a launch in `mode` would bind.
///
/// `profile` overrides the game's current one. `cancel` stops it with
/// [`Cancelled`] until [`SyncStep::Exchanging`]; the exchange itself always
/// finishes, so the profile and its sync state stay in step.
pub fn sync(
    game: &str,
    mode: &str,
    profile: Option<String>,
    direction: Direction,
    on_step: impl Fn(SyncStep),
    cancel: &AtomicBool,
) -> anyhow::Result<SyncReport> {
    on_step(SyncStep::Planning);
    let (registry, plan) = load_plan(game, mode, profile)?;
    let app = plan
        .config
        .app_id
        .as_deref()
        .and_then(|id| id.parse().ok())
        .context("the game has no numeric `app_id`")?;
    let ctx = LaunchCtx {
        plan: plan.clone(),
        session: stdg_exec::new_session_info(&std::env::temp_dir()),
        bindings: Vec::new(),
        run_kind: RunKind::DryRun,
        wine_prefix: None,
    };
    let output = stdg_exec::run_pipeline(&registry, ctx)?;
    let saves = GameSaves::new(&saves_store()?, &plan.game_id.0)?;
    let profile: ProfileName = match &plan.config.saves.profile {
        Some(name) => name.parse()?,
        None => saves.current()?,
    };
    let _lock = saves.lock(&profile)?;
    let files = CloudFiles {
        profile_dir: saves.profile_dir(&profile),
        cx: PathContext::from_env(Os::of(&plan.target), output.wine_prefix),
        dirs: save_dirs(&output.bindings),
    };
    let cloud = SteamCloud {
        app,
        login: steam_login()?,
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    on_step(SyncStep::Exchanging);
    let report = cloud.sync(&files, direction)?;
    Ok(SyncReport {
        game: game.to_string(),
        profile,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(result: &str) -> stdg_steamcloud::Error {
        stdg_steamcloud::Error::Call {
            method: "IAuthenticationService/Method".to_string(),
            result: result.to_string(),
        }
    }

    #[test]
    fn steam_results_are_read_by_name_or_number() {
        assert_eq!(eresult(&call("InvalidPassword (5)")), Some(5));
        assert_eq!(eresult(&call("EResult 65")), Some(65));
        assert_eq!(eresult(&call("garbage")), None);
        assert_eq!(eresult(&call("Name (x)")), None);
        assert_eq!(
            eresult(&stdg_steamcloud::Error::Logon("x".to_string())),
            None
        );
    }

    #[test]
    fn login_errors_are_sorted_and_read_as_steam_wrote_them() {
        let wrong = classify(
            call("InvalidPassword (5)"),
            &[INVALID_PASSWORD],
            LoginError::WrongPassword,
        );
        assert!(matches!(wrong, LoginError::WrongPassword(_)));
        assert_eq!(
            wrong.to_string(),
            "IAuthenticationService/Method: InvalidPassword (5)"
        );
        let code = classify(
            call("TwoFactorCodeMismatch (88)"),
            &[INVALID_LOGIN_AUTH_CODE, TWO_FACTOR_CODE_MISMATCH],
            LoginError::WrongCode,
        );
        assert!(matches!(code, LoginError::WrongCode(_)));
        let limited = classify(
            call("RateLimitExceeded (84)"),
            &[INVALID_PASSWORD],
            LoginError::WrongPassword,
        );
        assert!(matches!(limited, LoginError::RateLimited(_)));
        let other = classify(
            stdg_steamcloud::Error::Http("offline".to_string()),
            &[INVALID_PASSWORD],
            LoginError::WrongPassword,
        );
        assert!(matches!(other, LoginError::Steam(_)));
        assert_eq!(other.to_string(), "offline");
        assert_eq!(
            LoginError::TimedOut.to_string(),
            stdg_steamcloud::Error::Logon("the login was not confirmed in time".to_string())
                .to_string()
        );
    }
}

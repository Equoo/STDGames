//! Steam Cloud for save profiles, through the protocol the Steam client uses.
//!
//! A pull before the game brings cloud changes into the profile; a push after
//! it sends the profile's changes. Steam's names (`%WinAppDataLocalLow%Studio/
//! Game/save.dat`) are mapped through the launch's save dirs. When both sides
//! changed a file, the newer wins and the other copy goes to
//! `.steam-cloud-conflicts/` in the profile.
//!
//! Logging in uses Steam's web API like the Steam client; the refresh token is
//! kept in `$XDG_DATA_HOME/stdgames/steam-cloud/login.json` (0600).
//!
//! This crate has no feature flags.

mod auth;
mod cloud;
mod cm;
mod http;
mod proto;
mod sync;
mod ws;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use stdg_saves::{CloudFiles, CloudSync, SavesError};

pub use auth::{Guard, Login, PendingLogin, begin_login};
pub use cloud::{Listing, RemoteFile, Session, Upload, sha1};

use sync::{Layout, LocalFile, STATE_FILE, State, Step, plan_pull, plan_push};

/// Errors from Steam or the files.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No kept login.
    #[error("not logged in to Steam: run `stdgames steam login`")]
    NotLoggedIn,
    /// Steam refused the logon or the login.
    #[error("Steam login: {0}")]
    Logon(String),
    /// Steam refused a call.
    #[error("{method}: {result}")]
    Call {
        /// The service method.
        method: String,
        /// Steam's result code.
        result: String,
    },
    /// An HTTP request failed.
    #[error("{0}")]
    Http(String),
    /// Something unexpected from Steam.
    #[error("Steam: {0}")]
    Protocol(String),
    /// A local file operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Steam's `EResult`, by name when it is a common one.
pub(crate) fn eresult_name(result: u64) -> String {
    let name = match result {
        1 => "OK",
        2 => "Fail",
        5 => "InvalidPassword",
        8 => "InvalidParam",
        9 => "FileNotFound",
        15 => "AccessDenied",
        21 => "NotLoggedOn",
        25 => "LimitExceeded",
        34 => "LoggedInElsewhere",
        63 => "AccountLogonDenied",
        84 => "RateLimitExceeded",
        88 => "TwoFactorCodeMismatch",
        _ => return format!("EResult {result}"),
    };
    format!("{name} ({result})")
}

pub(crate) fn base64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

#[cfg(test)]
pub(crate) fn unbase64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .unwrap_or_default()
}

/// TLS crypto: *ring*, which builds without a C toolchain like aws-lc's.
#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange, not needed here"
)]
pub(crate) fn tls_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| Error::Protocol(format!("no randomness: {e}")))?;
    Ok(out)
}

/// Which way a sync goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Cloud to profile, before the game.
    Pull,
    /// Profile to cloud, after the game.
    Push,
}

/// What a sync did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Files copied from the cloud.
    pub downloaded: usize,
    /// Files sent to the cloud.
    pub uploaded: usize,
    /// Files deleted here because the cloud deleted them.
    pub deleted_here: usize,
    /// Files deleted in the cloud because they were deleted here.
    pub deleted_there: usize,
    /// Copies kept aside after both sides changed a file.
    pub conflicts: usize,
    /// Cloud files outside this launch's save dirs, left alone.
    pub unmapped: Vec<String>,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} down, {} up, {} deleted here, {} deleted in the cloud",
            self.downloaded, self.uploaded, self.deleted_here, self.deleted_there
        )?;
        if self.conflicts > 0 {
            write!(
                f,
                ", {} conflicts kept in .steam-cloud-conflicts",
                self.conflicts
            )?;
        }
        if !self.unmapped.is_empty() {
            write!(
                f,
                ", {} cloud files outside the save dirs",
                self.unmapped.len()
            )?;
        }
        Ok(())
    }
}

/// Steam Cloud for one game.
#[derive(Debug, Clone)]
pub struct SteamCloud {
    /// The game's Steam app id.
    pub app: u32,
    /// The kept login.
    pub login: PathBuf,
}

impl SteamCloud {
    /// Syncs the save dirs of `files` with the cloud.
    pub fn sync(&self, files: &CloudFiles, direction: Direction) -> Result<Report, Error> {
        let login = Login::load(&self.login)?.ok_or(Error::NotLoggedIn)?;
        let layout = Layout::new(files);
        let state_path = files.profile_dir.join(STATE_FILE);
        let state = State::load(&state_path)?;
        let mut session = Session::open(&login)?;
        let remote = session.list(self.app)?;

        let mut report = Report::default();
        let steps = match direction {
            Direction::Pull => {
                let local = |name: &str| {
                    let path = layout.path(name)?;
                    let here = local_file(&path).ok().flatten();
                    Some((path, here))
                };
                let (steps, unmapped) = plan_pull(&remote, &state, &local);
                report.unmapped = unmapped;
                steps
            }
            Direction::Push => {
                let mut locals = Vec::new();
                for (name, path) in layout.files()? {
                    if let Some(file) = local_file(&path)? {
                        locals.push((name, file));
                    }
                }
                plan_push(&remote, &state, &locals, &|name| layout.path(name))
            }
        };

        let conflicts = files.profile_dir.join(".steam-cloud-conflicts").join(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
                .to_string(),
        );
        let by_name = |name: &str| remote.files.iter().find(|f| f.name == name);
        let mut new_state = State::of(&remote.files);
        let mut uploads = Vec::new();
        let mut deletes = Vec::new();
        for step in steps {
            match step {
                Step::Download { name, path, backup } => {
                    let Some(r) = by_name(&name) else { continue };
                    if backup && path.is_file() {
                        keep_aside(&path, &conflicts.join(aside_name(&name)))?;
                        report.conflicts += 1;
                    }
                    let data = session.download(self.app, &name, &r.sha)?;
                    write_file(&path, &data, r.time)?;
                    report.downloaded += 1;
                }
                Step::DeleteLocal { path } => {
                    std::fs::remove_file(&path)?;
                    report.deleted_here += 1;
                }
                Step::BackupRemote { name } => {
                    let Some(r) = by_name(&name) else { continue };
                    let data = session.download(self.app, &name, &r.sha)?;
                    write_file(&conflicts.join(aside_name(&name)), &data, r.time)?;
                    report.conflicts += 1;
                }
                Step::Upload { name, path } => {
                    let Some(file) = local_file(&path)? else {
                        continue;
                    };
                    uploads.push(cloud::Upload {
                        name: name.clone(),
                        data: std::fs::read(&path)?,
                        time: file.time,
                    });
                    new_state.set(&name, file.sha);
                }
                Step::DeleteRemote { name } => {
                    new_state.remove(&name);
                    deletes.push(name);
                }
            }
        }
        if !uploads.is_empty() || !deletes.is_empty() {
            session.change(self.app, &uploads, &deletes)?;
            report.uploaded = uploads.len();
            report.deleted_there = deletes.len();
        }
        new_state.save(&state_path)?;
        Ok(report)
    }
}

impl CloudSync for SteamCloud {
    fn pull(&self, files: &CloudFiles) -> Result<(), SavesError> {
        let report = self
            .sync(files, Direction::Pull)
            .map_err(|e| SavesError::Cloud(e.to_string()))?;
        tracing::info!("Steam Cloud pull: {report}");
        Ok(())
    }

    fn push(&self, files: &CloudFiles) -> Result<(), SavesError> {
        let report = self
            .sync(files, Direction::Push)
            .map_err(|e| SavesError::Cloud(e.to_string()))?;
        tracing::info!("Steam Cloud push: {report}");
        Ok(())
    }
}

/// The file at `path` now, if there is one.
fn local_file(path: &Path) -> Result<Option<LocalFile>, Error> {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let time = std::fs::metadata(path)?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Ok(Some(LocalFile {
        path: path.to_path_buf(),
        sha: sha1(&data),
        time,
    }))
}

/// Writes `data` to `path` with mtime `time`, replacing it in one step.
fn write_file(path: &Path, data: &[u8], time: u64) -> Result<(), Error> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.stdg-tmp",
        path.file_name()
            .map_or_else(Default::default, |n| n.to_string_lossy())
    ));
    std::fs::write(&tmp, data)?;
    std::fs::File::options()
        .write(true)
        .open(&tmp)?
        .set_modified(UNIX_EPOCH + Duration::from_secs(time))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn keep_aside(path: &Path, to: &Path) -> Result<(), Error> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::copy(path, to)?;
    Ok(())
}

/// `%Token%a/b.sav` as `Token/a/b.sav`.
fn aside_name(name: &str) -> PathBuf {
    name.split(['/', '%'])
        .filter(|p| !p.is_empty() && *p != "..")
        .collect()
}

//! Clients: stores and tools games depend on (Steam, emulators...), started in
//! the background by the launcher and stopped by it.
//!
//! A client is a config with a `[client]` section. Starting one runs
//! `stdgames run --game <id> --mode <mode>` in its own process group, its
//! output in a log file; its pid and log live in a per-user state dir.
//!
//! ```no_run
//! use std::path::Path;
//! use std::sync::atomic::AtomicBool;
//! use stdg_launcher::clients::{self, DEFAULT_MODE};
//!
//! for client in clients::status(None, DEFAULT_MODE) {
//!     println!("{}: {}", client.id, client.state);
//! }
//! let stdgames = Path::new("target/release/stdgames");
//! let cancel = AtomicBool::new(false); // set it from another thread to give up
//! clients::ensure("steam", DEFAULT_MODE, Some(stdgames), |e| println!("{e:?}"), &cancel)?;
//! clients::stop("steam", DEFAULT_MODE, |e| println!("{e:?}"))?;
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use stdg_core::ClientConfig;

use crate::library::config_dirs;
use crate::plan::load_plan;
use crate::{Cancelled, deadline, sleep_unless_cancelled};

/// The mode a client starts in when none is given.
pub const DEFAULT_MODE: &str = "default";

/// Where a client is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientState {
    /// Not running.
    Stopped,
    /// Started by stdgames, not ready yet.
    Starting,
    /// Started by stdgames, and ready.
    Ready,
    /// Started some other way (by hand, by another script): counts as ready,
    /// and stdgames never stops it.
    ReadyExternal,
}

impl ClientState {
    /// Anything but [`ClientState::Stopped`].
    pub fn is_running(self) -> bool {
        self != Self::Stopped
    }
}

impl std::fmt::Display for ClientState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::ReadyExternal => "ready (started outside stdgames)",
        })
    }
}

/// What [`status`] reports for one client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientStatus {
    /// The client's config id.
    pub id: String,
    /// Where it is at.
    pub state: ClientState,
    /// Its processes started by stdgames.
    pub pids: Vec<u32>,
    /// Its log, when it was started by stdgames once.
    pub log: Option<PathBuf>,
    /// Needs a terminal: [`ensure`] refuses to start it, run
    /// `stdgames run --game <id> --mode <mode>` in one instead.
    pub interactive: bool,
}

/// How a client is ready, for [`ensure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ready {
    /// Started by stdgames, now or before.
    Managed,
    /// Started some other way.
    External,
}

/// How [`stop`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopOutcome {
    /// Started outside stdgames: left running.
    External,
    /// It was not running.
    NotRunning,
    /// It stopped (killed if it did not quit in its `stop_timeout`).
    Stopped,
}

/// What a client operation reports while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientEvent {
    /// Running the client's `setup` command, which makes `creates`.
    SettingUp {
        /// The client.
        id: String,
        /// The path the command makes.
        creates: String,
    },
    /// Starting the client in the background.
    Starting {
        /// The client.
        id: String,
        /// Where its output goes.
        log: PathBuf,
    },
    /// Waiting until it is ready (the user may have to log in to it).
    Waiting {
        /// The client.
        id: String,
        /// How long at most.
        timeout: Duration,
    },
    /// Still running after its `stop_timeout`: killing it.
    Killing {
        /// The client.
        id: String,
    },
    /// [`stop_all`] or [`end_session`] handled one client.
    Stopped {
        /// The client.
        id: String,
        /// How it went.
        outcome: StopOutcome,
    },
    /// [`stop_all`] or [`end_session`] could not stop one client; the others
    /// are still stopped and the call ends with an error.
    StopFailed {
        /// The client.
        id: String,
        /// Why, with its causes.
        error: String,
    },
}

/// A loaded client config.
#[derive(Debug, Clone)]
pub struct Client {
    id: String,
    mode: String,
    config: ClientConfig,
}

impl Client {
    /// Loads the config `id` in `mode`; an error if it has no `[client]`.
    pub fn load(id: &str, mode: &str) -> anyhow::Result<Self> {
        let (_, plan) = load_plan(id, mode, None)?;
        let config = plan
            .config
            .client
            .with_context(|| format!("`{id}` has no [client] section"))?;
        Ok(Self {
            id: id.to_string(),
            mode: mode.to_string(),
            config,
        })
    }

    /// The client's config id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The mode it was loaded in.
    pub fn mode(&self) -> &str {
        &self.mode
    }

    /// Its `[client]` section, resolved.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// The client's processes, by `argv[0]` prefix.
    pub fn pids(&self) -> Vec<u32> {
        let mut pids: Vec<u32> = self
            .config
            .running
            .process
            .iter()
            .flat_map(|p| processes_under(p))
            .collect();
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    /// The background launcher started by [`ensure`], while it lives.
    fn launcher(&self) -> Option<u32> {
        let pid = std::fs::read_to_string(self.file("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        alive(pid).then_some(pid)
    }

    /// Started by this launcher.
    fn own(&self) -> bool {
        if self.config.running.process.is_empty() {
            self.launcher().is_some()
        } else {
            !self.pids().is_empty()
        }
    }

    /// Started some other way: by hand, by another script.
    pub fn external(&self) -> bool {
        !self.own()
            && self.launcher().is_none()
            && self
                .config
                .running
                .name
                .as_deref()
                .is_some_and(|name| !processes_named(name).is_empty())
    }

    /// Runs, started by stdgames or not.
    pub fn running(&self) -> bool {
        self.own() || self.external()
    }

    /// Usable: its `ready` checks hold (the `ready.command` is run).
    pub fn ready(&self) -> bool {
        let ready = &self.config.ready;
        if !self.own() {
            return self.external();
        }
        let file_ok = ready.file.as_ref().is_none_or(|f| Path::new(f).exists());
        let command_ok = ready.command.as_ref().is_none_or(|cmd| {
            cmd.split_first().is_some_and(|(program, args)| {
                Command::new(program)
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            })
        });
        file_ok && command_ok
    }

    /// Where it is at; runs the `ready` checks.
    pub fn state(&self) -> ClientState {
        match (self.running(), self.ready()) {
            _ if self.external() => ClientState::ReadyExternal,
            (true, true) => ClientState::Ready,
            (true, false) => ClientState::Starting,
            (false, _) if self.launcher().is_some() => ClientState::Starting,
            (false, _) => ClientState::Stopped,
        }
    }

    /// Its state, pids and log.
    pub fn status(&self) -> ClientStatus {
        let state = self.state();
        let log = self.log_path();
        ClientStatus {
            id: self.id.clone(),
            state,
            pids: self.pids(),
            log: log.is_file().then_some(log),
            interactive: self.config.interactive,
        }
    }

    /// Where the output of the client started by stdgames goes.
    pub fn log_path(&self) -> PathBuf {
        self.file("log")
    }

    fn file(&self, ext: &str) -> PathBuf {
        state_dir().join(format!("{}.{ext}", self.id))
    }

    /// Held while checking and starting; the child does not inherit it.
    fn lock(&self) -> anyhow::Result<std::fs::File> {
        let dir = state_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = self.file("lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.lock()
            .with_context(|| format!("locking {}", path.display()))?;
        Ok(file)
    }

    fn spawn(&self, bin: Option<&Path>) -> anyhow::Result<Child> {
        let dir = state_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let log_path = self.log_path();
        let log = std::fs::File::create(&log_path)
            .with_context(|| format!("creating {}", log_path.display()))?;
        let bin = match bin {
            Some(bin) => bin.to_path_buf(),
            None => std::env::current_exe()?,
        };
        let child = Command::new(bin)
            .args(["run", "--game", &self.id, "--mode", &self.mode])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            // Own process group: survives the terminal and the game's launcher.
            .process_group(0)
            .spawn()
            .context("starting the client")?;
        std::fs::write(self.file("pid"), child.id().to_string())?;
        Ok(child)
    }

    /// Polls until ready, the client gone, the timeout or `cancel`.
    fn wait_ready(
        &self,
        mut child: Option<&mut Child>,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> anyhow::Result<()> {
        let id = &self.id;
        let deadline = deadline(timeout);
        loop {
            if self.ready() {
                return Ok(());
            }
            let exited = match &mut child {
                Some(child) => child.try_wait()?.is_some(),
                None => !self.running() && self.launcher().is_none(),
            };
            if exited {
                bail!(
                    "client {id} stopped before being ready; see {}",
                    self.log_path().display()
                );
            }
            if Instant::now() > deadline {
                bail!(
                    "client {id} not ready after {}s; it keeps running, see {}",
                    timeout.as_secs(),
                    self.log_path().display()
                );
            }
            // A command check may be a heavy program.
            let poll = if self.config.ready.command.is_some() {
                2000
            } else {
                500
            };
            sleep_unless_cancelled(Duration::from_millis(poll), cancel)?;
        }
    }
}

/// Runs the client's `setup` command when what it makes is missing.
///
/// `cancel` kills the command and returns [`Cancelled`].
pub fn setup(
    id: &str,
    config: &ClientConfig,
    on_event: impl Fn(ClientEvent),
    cancel: &AtomicBool,
) -> anyhow::Result<()> {
    let Some(setup) = &config.setup else {
        return Ok(());
    };
    if Path::new(&setup.creates).exists() {
        return Ok(());
    }
    let Some((program, args)) = setup.command.split_first() else {
        bail!("`{id}` [client] setup.command is empty");
    };
    on_event(ClientEvent::SettingUp {
        id: id.to_string(),
        creates: setup.creates.clone(),
    });
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .spawn()
        .with_context(|| format!("running {program}"))?;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("running {program}"))?
        {
            break status;
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Cancelled.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !status.success() || !Path::new(&setup.creates).exists() {
        bail!(
            "client {id}: setup failed ({status}), {} missing",
            setup.creates
        );
    }
    Ok(())
}

/// Starts the client unless it runs, then waits until it is ready.
///
/// `bin` is the `stdgames` binary that runs it (`None`: this executable,
/// for the CLI itself). Two calls at once start it once. `cancel` stops the
/// setup or the wait with [`Cancelled`]; a client already started keeps
/// running. Errors when it needs a terminal ([`ClientStatus::interactive`])
/// and is not running, stops before being ready, or is not ready in its
/// `ready.timeout`.
pub fn ensure(
    id: &str,
    mode: &str,
    bin: Option<&Path>,
    on_event: impl Fn(ClientEvent),
    cancel: &AtomicBool,
) -> anyhow::Result<Ready> {
    let client = Client::load(id, mode)?;
    setup(id, &client.config, &on_event, cancel)?;
    if client.external() {
        return Ok(Ready::External);
    }
    if client.ready() {
        return Ok(Ready::Managed);
    }
    if client.config.interactive && !client.running() {
        bail!(
            "client {id} is not ready and needs the terminal: run `stdgames client start {id}` first"
        );
    }
    let mut child = {
        // Two launches at once start one client.
        let _lock = client.lock()?;
        if client.running() || client.launcher().is_some() {
            None
        } else {
            on_event(ClientEvent::Starting {
                id: id.to_string(),
                log: client.log_path(),
            });
            Some(client.spawn(bin)?)
        }
    };
    let timeout = Duration::from_secs(client.config.ready.timeout);
    on_event(ClientEvent::Waiting {
        id: id.to_string(),
        timeout,
    });
    client.wait_ready(child.as_mut(), timeout, cancel)?;
    Ok(Ready::Managed)
}

/// Asks a running client to quit (SIGTERM), then kills it after its
/// `stop_timeout`. A client started outside stdgames is left running.
pub fn stop(id: &str, mode: &str, on_event: impl Fn(ClientEvent)) -> anyhow::Result<StopOutcome> {
    let client = Client::load(id, mode)?;
    if client.config.running.process.is_empty() {
        bail!("`{id}` has no [client] running.process to find its processes");
    }
    if client.external() {
        return Ok(StopOutcome::External);
    }
    let pids = client.pids();
    if pids.is_empty() && client.launcher().is_none() {
        return Ok(StopOutcome::NotRunning);
    }
    signal("TERM", &pids);
    let gone = |c: &Client| c.pids().is_empty() && c.launcher().is_none();
    if !wait_until(Duration::from_secs(client.config.stop_timeout), || {
        gone(&client)
    }) {
        on_event(ClientEvent::Killing { id: id.to_string() });
        signal("KILL", &client.pids());
        // The launcher still copies the kept files when it returns.
        wait_until(Duration::from_secs(10), || gone(&client));
    }
    Ok(StopOutcome::Stopped)
}

/// Stops every client this launcher started, e.g. at logout.
pub fn stop_all(on_event: impl Fn(ClientEvent)) -> anyhow::Result<()> {
    stop_where(|_| true, on_event)
}

/// Stops the clients with `stop_after = "session"`, e.g. when a player
/// leaves; their launchers save their `persist` files.
pub fn end_session(on_event: impl Fn(ClientEvent)) -> anyhow::Result<()> {
    stop_where(|c| c.stop_after == stdg_core::StopAfter::Session, on_event)
}

/// Stops each running client this launcher started whose config passes `keep`.
fn stop_where(
    keep: impl Fn(&ClientConfig) -> bool,
    on_event: impl Fn(ClientEvent),
) -> anyhow::Result<()> {
    let mut failed = Vec::new();
    for id in known_clients() {
        let Ok(client) = Client::load(&id, DEFAULT_MODE) else {
            continue;
        };
        let started = client.own() || client.launcher().is_some();
        if started && keep(&client.config) {
            match stop(&id, DEFAULT_MODE, &on_event) {
                Ok(outcome) => on_event(ClientEvent::Stopped {
                    id: id.clone(),
                    outcome,
                }),
                Err(e) => {
                    on_event(ClientEvent::StopFailed {
                        id: id.clone(),
                        error: format!("{e:#}"),
                    });
                    failed.push(id);
                }
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        bail!("could not stop: {}", failed.join(", "))
    }
}

/// The status of client `id`, or of every client when `None`, in `mode`.
/// Configs that do not load as clients are left out. Runs `ready` checks.
pub fn status(id: Option<&str>, mode: &str) -> Vec<ClientStatus> {
    let ids = match id {
        Some(id) => vec![id.to_string()],
        None => known_clients(),
    };
    ids.iter()
        .filter_map(|id| Client::load(id, mode).ok())
        .map(|client| client.status())
        .collect()
}

/// Whether client `id` runs, started by stdgames or not.
pub fn is_running(id: &str) -> bool {
    Client::load(id, DEFAULT_MODE).is_ok_and(|c| c.running())
}

/// A game's `needs` entry, `id` or `id:mode`, as `(id, mode)`.
pub fn parse_need(need: &str) -> (&str, &str) {
    need.split_once(':').unwrap_or((need, DEFAULT_MODE))
}

/// The ids of the configs with a `[client]` line, sorted; [`Client::load`]
/// tells the real ones.
pub fn known_clients() -> Vec<String> {
    let mut ids: Vec<String> = config_dirs()
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let text = std::fs::read_to_string(&path).ok()?;
            text.lines()
                .any(|l| l.trim() == "[client]")
                .then(|| path.file_stem()?.to_str().map(str::to_string))?
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn uid() -> u32 {
    std::fs::metadata("/proc/self").map_or(0, |m| m.uid())
}

/// Per-user dir for pid and log files.
fn state_dir() -> PathBuf {
    std::env::temp_dir().join(format!("stdgames-{}/clients", uid()))
}

/// This user's processes whose `argv[0]` starts with `prefix`.
fn processes_under(prefix: &str) -> Vec<u32> {
    let me = uid();
    let mut pids: Vec<u32> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            if e.metadata().ok()?.uid() != me || !alive(pid) {
                return None;
            }
            let cmdline = std::fs::read(e.path().join("cmdline")).ok()?;
            let argv0 = cmdline.split(|b| *b == 0).next()?;
            argv0.starts_with(prefix.as_bytes()).then_some(pid)
        })
        .collect();
    pids.sort_unstable();
    pids
}

/// This user's processes named `name` (`/proc/PID/comm`).
fn processes_named(name: &str) -> Vec<u32> {
    let me = uid();
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            if e.metadata().ok()?.uid() != me || !alive(pid) {
                return None;
            }
            let comm = std::fs::read_to_string(e.path().join("comm")).ok()?;
            (comm.trim_end() == name).then_some(pid)
        })
        .collect()
}

/// Exists and is not a zombie.
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state != "Z")
    })
}

fn signal(name: &str, pids: &[u32]) {
    if pids.is_empty() {
        return;
    }
    let _ = Command::new("kill")
        .arg(format!("-{name}"))
        .args(pids.iter().map(u32::to_string))
        .stderr(Stdio::null())
        .status();
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = deadline(timeout);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    done()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn client(id: &str, config: ClientConfig) -> Client {
        Client {
            id: format!("{id}-{}", std::process::id()),
            mode: DEFAULT_MODE.to_string(),
            config,
        }
    }

    fn config() -> ClientConfig {
        ClientConfig {
            running: stdg_core::RunningCheck::default(),
            ready: stdg_core::ReadyCheck::default(),
            stop_timeout: 1,
            stop_after: stdg_core::StopAfter::Never,
            setup: None,
            interactive: false,
        }
    }

    #[test]
    fn two_launches_at_once_start_the_client_once() {
        let client = client("lock-test", config());
        let started = std::sync::atomic::AtomicU32::new(0);
        let marker = client.file("started");
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    let _lock = client.lock().expect("lock");
                    if !marker.exists() {
                        std::thread::sleep(Duration::from_millis(100));
                        std::fs::write(&marker, "").expect("write");
                        started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                });
            }
        });
        let _ = std::fs::remove_file(&marker);
        let _ = std::fs::remove_file(client.file("lock"));
        assert_eq!(started.into_inner(), 1);
    }

    #[test]
    fn needs_default_to_the_default_mode() {
        assert_eq!(parse_need("steam"), ("steam", "default"));
        assert_eq!(parse_need("retroarch:snes"), ("retroarch", "snes"));
    }

    #[test]
    fn this_process_is_found_by_its_argv0_and_is_alive() {
        let me = std::process::id();
        let argv0 = std::env::args().next().expect("argv0");
        assert!(alive(me));
        assert!(processes_under(&argv0).contains(&me));
        let comm = std::fs::read_to_string("/proc/self/comm").expect("comm");
        assert!(processes_named(comm.trim_end()).contains(&me));
        assert_eq!(processes_under("/nonexistent/prefix/"), Vec::<u32>::new());
    }

    #[test]
    fn states_read_as_the_cli_prints_them() {
        let shown: Vec<String> = [
            ClientState::Stopped,
            ClientState::Starting,
            ClientState::Ready,
            ClientState::ReadyExternal,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            shown,
            [
                "stopped",
                "starting",
                "ready",
                "ready (started outside stdgames)"
            ]
        );
        assert!(!ClientState::Stopped.is_running());
        assert!(ClientState::ReadyExternal.is_running());
    }

    #[test]
    fn a_client_never_started_is_stopped() {
        let client = client("never-started", config());
        let status = client.status();
        assert_eq!(status.state, ClientState::Stopped);
        assert_eq!(status.log, None);
        assert_eq!(status.pids, Vec::<u32>::new());
        assert!(status.id.starts_with("never-started-"));
    }

    fn setup_config(creates: &Path, command: &[&str]) -> ClientConfig {
        ClientConfig {
            setup: Some(stdg_core::config::Setup {
                creates: creates.display().to_string(),
                command: command.iter().map(ToString::to_string).collect(),
            }),
            ..config()
        }
    }

    #[test]
    fn setup_runs_until_its_file_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let made = dir.path().join("made");
        let never = AtomicBool::new(false);
        let events = Mutex::new(Vec::new());
        let on_event = |e| events.lock().expect("lock").push(e);

        let touch = setup_config(&made, &["touch", &made.display().to_string()]);
        setup("c", &touch, on_event, &never).expect("setup");
        assert!(made.is_file());
        assert_eq!(events.lock().expect("lock").len(), 1);
        // Done once: not run again.
        setup("c", &touch, on_event, &never).expect("setup");
        assert_eq!(events.lock().expect("lock").len(), 1);

        let fails = setup_config(&dir.path().join("absent"), &["true"]);
        let err = setup("c", &fails, |_| {}, &never).expect_err("nothing made");
        assert!(
            err.to_string().starts_with("client c: setup failed"),
            "{err}"
        );
        let empty = setup_config(&dir.path().join("absent"), &[]);
        let err = setup("c", &empty, |_| {}, &never).expect_err("no command");
        assert_eq!(err.to_string(), "`c` [client] setup.command is empty");
        let missing = setup_config(&dir.path().join("absent"), &["/nonexistent/program"]);
        let err = setup("c", &missing, |_| {}, &never).expect_err("no program");
        assert_eq!(err.to_string(), "running /nonexistent/program");
    }

    #[test]
    fn a_cancelled_setup_kills_its_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = setup_config(&dir.path().join("absent"), &["sleep", "30"]);
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let err = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                cancel.store(true, Ordering::Relaxed);
            });
            setup("c", &config, |_| {}, &cancel).expect_err("cancelled")
        });
        assert!(crate::is_cancelled(&err), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn waiting_for_a_client_stops_on_cancel_or_when_it_exits() {
        let client = client("wait-test", config());
        let cancel = AtomicBool::new(true);
        let mut child = Command::new("sleep").arg("30").spawn().expect("sleep");
        let err = client
            .wait_ready(Some(&mut child), Duration::from_secs(60), &cancel)
            .expect_err("cancelled");
        assert!(crate::is_cancelled(&err), "{err:#}");
        let _ = child.kill();
        let _ = child.wait();

        let never = AtomicBool::new(false);
        let err = client
            .wait_ready(Some(&mut child), Duration::from_secs(60), &never)
            .expect_err("exited");
        assert!(
            err.to_string().contains("stopped before being ready"),
            "{err}"
        );
        let err = client
            .wait_ready(None, Duration::from_secs(60), &never)
            .expect_err("not running");
        assert!(
            err.to_string().contains("stopped before being ready"),
            "{err}"
        );
    }
}

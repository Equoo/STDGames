//! `stdgames client start|stop|status`: stores and tools games depend on.

use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use clap::Subcommand;
use stdg_core::ClientConfig;

use crate::loading::{CONFIG_DIRS, load_plan};

/// The mode a client starts in when none is given.
pub(crate) const DEFAULT_MODE: &str = "default";

#[derive(Debug, Subcommand)]
pub(crate) enum ClientCommand {
    /// Start a client in the background and wait until it is ready.
    Start {
        /// Client id: clients/<id>.toml.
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

/// A loaded client config.
struct Client {
    id: String,
    mode: String,
    config: ClientConfig,
}

impl Client {
    fn load(id: &str, mode: &str) -> anyhow::Result<Self> {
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

    /// The client's processes, by `argv[0]` prefix.
    fn pids(&self) -> Vec<u32> {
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

    /// The background launcher started by `client start`, while it lives.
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
    fn external(&self) -> bool {
        !self.own()
            && self.launcher().is_none()
            && self
                .config
                .running
                .name
                .as_deref()
                .is_some_and(|name| !processes_named(name).is_empty())
    }

    fn running(&self) -> bool {
        self.own() || self.external()
    }

    fn ready(&self) -> bool {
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

    fn spawn(&self) -> anyhow::Result<Child> {
        let dir = state_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let log_path = self.file("log");
        let log = std::fs::File::create(&log_path)
            .with_context(|| format!("creating {}", log_path.display()))?;
        let child = Command::new(std::env::current_exe()?)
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
}

/// Runs the client's `setup` command when what it creates is missing.
#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn setup(id: &str, config: &ClientConfig) -> anyhow::Result<()> {
    let Some(setup) = &config.setup else {
        return Ok(());
    };
    if Path::new(&setup.creates).exists() {
        return Ok(());
    }
    let Some((program, args)) = setup.command.split_first() else {
        bail!("`{id}` [client] setup.command is empty");
    };
    println!("client {id}: setting up {}", setup.creates);
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("running {program}"))?;
    if !status.success() || !Path::new(&setup.creates).exists() {
        bail!(
            "client {id}: setup failed ({status}), {} missing",
            setup.creates
        );
    }
    Ok(())
}

/// Starts the client unless it runs, then waits until it is ready.
#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
pub(crate) fn ensure(id: &str, mode: &str) -> anyhow::Result<()> {
    let client = Client::load(id, mode)?;
    setup(id, &client.config)?;
    if client.external() {
        println!("client {id}: ready (started outside stdgames)");
        return Ok(());
    }
    if client.ready() {
        println!("client {id}: ready");
        return Ok(());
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
            println!(
                "client {id}: starting (log: {})",
                client.file("log").display()
            );
            Some(client.spawn()?)
        }
    };
    let timeout = Duration::from_secs(client.config.ready.timeout);
    println!(
        "client {id}: waiting until ready (up to {}s; log in if it asks)",
        timeout.as_secs()
    );
    let deadline = Instant::now() + timeout;
    loop {
        if client.ready() {
            println!("client {id}: ready");
            return Ok(());
        }
        let exited = match &mut child {
            Some(child) => child.try_wait()?.is_some(),
            None => !client.running() && client.launcher().is_none(),
        };
        if exited {
            bail!(
                "client {id} stopped before being ready; see {}",
                client.file("log").display()
            );
        }
        if Instant::now() > deadline {
            bail!(
                "client {id} not ready after {}s; it keeps running, see {}",
                timeout.as_secs(),
                client.file("log").display()
            );
        }
        // A command check may be a heavy program.
        let poll = if client.config.ready.command.is_some() {
            2000
        } else {
            500
        };
        std::thread::sleep(Duration::from_millis(poll));
    }
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
fn stop(id: &str, mode: &str) -> anyhow::Result<()> {
    let client = Client::load(id, mode)?;
    if client.config.running.process.is_empty() {
        bail!("`{id}` has no [client] running.process to find its processes");
    }
    if client.external() {
        println!("client {id}: started outside stdgames, left running");
        return Ok(());
    }
    let pids = client.pids();
    if pids.is_empty() && client.launcher().is_none() {
        println!("client {id}: not running");
        return Ok(());
    }
    signal("TERM", &pids);
    let gone = |c: &Client| c.pids().is_empty() && c.launcher().is_none();
    if !wait_until(Duration::from_secs(client.config.stop_timeout), || {
        gone(&client)
    }) {
        println!("client {id}: still running, killing it");
        signal("KILL", &client.pids());
        // The launcher still copies the kept files when it returns.
        wait_until(Duration::from_secs(10), || gone(&client));
    }
    println!("client {id}: stopped");
    Ok(())
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
fn status(id: Option<String>, mode: &str) {
    let ids = match id {
        Some(id) => vec![id],
        None => known_clients(),
    };
    for id in ids {
        let Ok(client) = Client::load(&id, mode) else {
            continue;
        };
        let state = match (client.running(), client.ready()) {
            _ if client.external() => "ready (started outside stdgames)",
            (true, true) => "ready",
            (true, false) => "starting",
            (false, _) if client.launcher().is_some() => "starting",
            (false, _) => "stopped",
        };
        println!("{id}: {state}");
        let pids = client.pids();
        if !pids.is_empty() {
            println!("  pids: {pids:?}");
        }
        if client.file("log").is_file() {
            println!("  log: {}", client.file("log").display());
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
            if foreground || Client::load(&id, &mode)?.config.interactive {
                crate::run::run(&id, &mode, None, crate::run::Program::Game).map(|_| ())
            } else {
                ensure(&id, &mode)
            }
        }
        ClientCommand::Stop {
            id: Some(id), mode, ..
        } => stop(&id, &mode),
        ClientCommand::Stop { id: None, .. } => stop_where(|_| true),
        ClientCommand::Status { id, mode } => {
            status(id, &mode);
            Ok(())
        }
    }
}

/// `stdgames session end`: stops the clients with `stop_after = "session"`.
pub(crate) fn session_end() -> anyhow::Result<()> {
    stop_where(|c| c.stop_after == stdg_core::StopAfter::Session)
}

/// Stops each running client this launcher started whose config passes `keep`.
fn stop_where(keep: impl Fn(&ClientConfig) -> bool) -> anyhow::Result<()> {
    let mut failed = Vec::new();
    for id in known_clients() {
        let Ok(client) = Client::load(&id, DEFAULT_MODE) else {
            continue;
        };
        let started = client.own() || client.launcher().is_some();
        if started
            && keep(&client.config)
            && let Err(e) = stop(&id, DEFAULT_MODE)
        {
            tracing::error!("stopping {id}: {e:#}");
            failed.push(id);
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        bail!("could not stop: {}", failed.join(", "))
    }
}

/// Whether the client runs, started by stdgames or not.
pub(crate) fn is_running(id: &str) -> bool {
    Client::load(id, DEFAULT_MODE).is_ok_and(|c| c.running())
}

/// `id` or `id:mode`.
pub(crate) fn parse_need(need: &str) -> (&str, &str) {
    need.split_once(':').unwrap_or((need, DEFAULT_MODE))
}

/// Configs with a `[client]` section are filtered by `Client::load`.
fn known_clients() -> Vec<String> {
    let mut ids: Vec<String> = CONFIG_DIRS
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
    let deadline = Instant::now() + timeout;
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
    use super::*;

    #[test]
    fn two_launches_at_once_start_the_client_once() {
        let client = Client {
            id: format!("lock-test-{}", std::process::id()),
            mode: DEFAULT_MODE.to_string(),
            config: ClientConfig {
                running: stdg_core::RunningCheck::default(),
                ready: stdg_core::ReadyCheck::default(),
                stop_timeout: 1,
                stop_after: stdg_core::StopAfter::Never,
                setup: None,
                interactive: false,
            },
        };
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
}

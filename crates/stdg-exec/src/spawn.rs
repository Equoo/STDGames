//! Turns a resolved `CommandSpec` into an actual running process.

use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicI32, Ordering};

use stdg_core::{ArgValue, CommandSpec, SessionGuard};

use crate::error::ExecError;

/// Builds a `std::process::Command` from a `CommandSpec`.
pub fn to_std_command(spec: &CommandSpec) -> Result<Command, ExecError> {
    let program = spec.program.as_ref().ok_or(ExecError::MissingProgram)?;
    let mut cmd = Command::new(program.effective());

    for arg in &spec.args {
        cmd.arg(arg.render());
    }
    for (key, value) in &spec.env {
        cmd.env(key, value.render());
    }
    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd.effective());
    }

    Ok(cmd)
}

/// Spawns `spec`, hands its pid to the guards, and waits.
pub fn spawn_and_wait(
    spec: &CommandSpec,
    guards: &[Box<dyn SessionGuard>],
) -> Result<ExitStatus, ExecError> {
    let mut cmd = to_std_command(spec)?;
    // Before the spawn: a logout's SIGTERM must not end the launcher first.
    let _forwarding = Forwarding::install();
    let mut child = cmd.spawn().map_err(|source| ExecError::Spawn {
        program: cmd.get_program().into(),
        source,
    })?;
    CHILD.store(i32::try_from(child.id()).unwrap_or(0), Ordering::SeqCst);
    let pending = PENDING.swap(0, Ordering::SeqCst);
    if pending != 0 {
        forward(pending);
    }

    for guard in guards {
        guard.adopt_pid(child.id());
    }

    let status = child.wait().map_err(ExecError::Wait)?;
    Ok(match &spec.status_file {
        // A wrapper ending fine without the file never ran the command.
        Some(file) => read_status_file(file).unwrap_or(if status.success() {
            ExitStatus::from_raw(127 << 8)
        } else {
            status
        }),
        None => status,
    })
}

/// The child signals are passed to; 0 before the spawn.
static CHILD: AtomicI32 = AtomicI32::new(0);
/// A signal received before the spawn, passed on right after it.
static PENDING: AtomicI32 = AtomicI32::new(0);

/// Signals that would end the launcher before it saves and cleans up.
const FORWARDED: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

extern "C" fn forward(signal: libc::c_int) {
    let pid = CHILD.load(Ordering::SeqCst);
    if pid == 0 {
        PENDING.store(signal, Ordering::SeqCst);
    } else {
        // SAFETY: kill() is async-signal-safe and shares no memory.
        #[expect(unsafe_code, reason = "libc::kill has no safe std equivalent")]
        unsafe {
            libc::kill(pid, signal);
        }
    }
}

/// Passes [`FORWARDED`] signals to the child while it runs, then restores them.
struct Forwarding;

impl Forwarding {
    fn install() -> Self {
        set_handler(forward as extern "C" fn(libc::c_int) as libc::sighandler_t);
        Self
    }
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        set_handler(libc::SIG_DFL);
        CHILD.store(0, Ordering::SeqCst);
        PENDING.store(0, Ordering::SeqCst);
    }
}

#[expect(unsafe_code, reason = "sigaction has no safe std equivalent")]
fn set_handler(handler: libc::sighandler_t) {
    for signal in FORWARDED {
        // SAFETY: a zeroed sigaction is valid; the handler only calls kill().
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handler;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&raw mut action.sa_mask);
            libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        }
    }
}

/// The exit code written by the wrapped command; `None` when it never ran or
/// the wrapper was killed first.
fn read_status_file(file: &Path) -> Option<ExitStatus> {
    let code = std::fs::read_to_string(file)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok());
    if code.is_none() {
        tracing::warn!(
            "{} was not written: the command never ran or was killed",
            file.display()
        );
    }
    code.map(|code| ExitStatus::from_raw(code << 8))
}

/// One-line rendering of a command.
#[derive(Debug)]
pub struct DisplayCommand<'a>(pub &'a CommandSpec);

impl std::fmt::Display for DisplayCommand<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let spec = self.0;
        let program = spec
            .program
            .as_ref()
            .map(|p| p.effective().display().to_string())
            .unwrap_or_default();
        let args: Vec<String> = spec.args.iter().map(ArgValue::render).collect();
        write!(
            f,
            "{}",
            std::iter::once(program)
                .chain(args)
                .collect::<Vec<_>>()
                .join(" ")
        )
    }
}

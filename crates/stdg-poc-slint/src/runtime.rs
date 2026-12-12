//! Runs the `stdgames` CLI as a subprocess: for launches (`stdgames run`,
//! which owns the game's process and its signals) and for clients that need
//! a terminal (`stdgames client start <id>`). The rest of the runtime is the
//! `stdg-launcher` API ([`crate::backend`]).
//!
//! A worker thread spawns the binary, streams its stdout and stderr line by
//! line, and reports the exit status. Callers get [`Event`]s on whatever
//! thread read them and post them to the UI themselves
//! (`slint::invoke_from_event_loop`); nothing here blocks the UI thread.

use std::{
    io::Read,
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::Arc,
    thread,
};

/// The `stdgames` binary: `$STDG_BIN`, else the one next to this executable
/// (`target/<profile>/`), else `stdgames` from `PATH`.
pub fn binary() -> PathBuf {
    if let Some(path) = std::env::var_os("STDG_BIN").filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("stdgames")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("stdgames"))
}

/// Whether [`binary`] can be run at all (a path that exists, or found in `PATH`).
pub fn binary_found() -> bool {
    let bin = binary();
    if bin.components().count() > 1 {
        return bin.is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(&bin).is_file()))
}

/// Which output a line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Out,
    Err,
}

/// What a running command reports.
#[derive(Debug, Clone)]
pub enum Event {
    /// One line, without its end and without terminal escapes.
    Line(Stream, String),
    /// Text left without a line end that looks like a question (`...: `).
    Prompt(String),
    /// The process ended: its exit code, `None` when killed by a signal.
    Exit(Option<i32>),
    /// The process could not be started.
    Failed(String),
}

/// A running command.
#[derive(Clone)]
pub struct Job {
    pid: u32,
    /// Its input: a pipe held open (and never written) while it runs.
    _stdin: Option<Arc<ChildStdin>>,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl Job {
    /// Asks the command to end (SIGTERM). `stdgames run` forwards it to the
    /// game and still saves its persisted files before exiting.
    pub fn terminate(&self) {
        self.signal(libc::SIGTERM);
    }

    /// Ends it now (SIGKILL): the last resort when SIGTERM was not enough.
    pub fn kill(&self) {
        self.signal(libc::SIGKILL);
    }

    fn signal(&self, signal: libc::c_int) {
        let Ok(pid) = libc::pid_t::try_from(self.pid) else {
            return;
        };
        // SAFETY: kill(2) on our own child's pid; no memory is shared.
        #[expect(unsafe_code, reason = "std has no way to send SIGTERM")]
        unsafe {
            libc::kill(pid, signal);
        }
    }
}

/// Starts `stdgames <args>`; `on_event` gets its lines, then its exit.
///
/// # Errors
///
/// None: a failed start is reported as [`Event::Failed`] (and `None` returned).
pub fn spawn(args: &[String], on_event: impl Fn(Event) + Send + Sync + 'static) -> Option<Job> {
    let on_event = Arc::new(on_event);
    let mut command = Command::new(binary());
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // No colors from `tracing` (it colors even into a pipe).
        .env("NO_COLOR", "1")
        .env("RUST_LOG_STYLE", "never")
        // The UI synced the server's configs at startup.
        .env(stdg_launcher::server::NO_SYNC_ENV, "1");
    let mut child: Child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            on_event(Event::Failed(format!("{}: {error}", binary().display())));
            return None;
        }
    };
    let job = Job {
        pid: child.id(),
        _stdin: child.stdin.take().map(Arc::new),
    };
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|s| (Stream::Out, Box::new(s) as Box<dyn Read + Send>)),
        child
            .stderr
            .take()
            .map(|s| (Stream::Err, Box::new(s) as Box<dyn Read + Send>)),
    ]
    .into_iter()
    .flatten()
    .map(|(stream, reader)| {
        let on_event = on_event.clone();
        thread::spawn(move || read_lines(reader, stream, &*on_event))
    })
    .collect();
    thread::spawn(move || {
        let status = child.wait();
        // Every line before the exit.
        for reader in readers {
            let _ = reader.join();
        }
        on_event(match status {
            Ok(status) => Event::Exit(status.code()),
            Err(error) => Event::Failed(error.to_string()),
        });
    });
    Some(job)
}

fn read_lines(mut reader: Box<dyn Read + Send>, stream: Stream, on_event: &dyn Fn(Event)) {
    let mut pending = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        pending.extend_from_slice(&chunk[..read]);
        // `\r` too: progress lines redraw themselves with it.
        while let Some(end) = pending.iter().position(|&b| b == b'\n' || b == b'\r') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let text = strip_escapes(&String::from_utf8_lossy(&line[..line.len() - 1]));
            if !text.trim().is_empty() {
                on_event(Event::Line(stream, text));
            }
        }
        // A prompt is printed without a line end and waits.
        let text = String::from_utf8_lossy(&pending).to_string();
        if text.ends_with(": ") || text.ends_with("? ") {
            on_event(Event::Prompt(strip_escapes(text.trim_end())));
            pending.clear();
        }
    }
    let text = strip_escapes(&String::from_utf8_lossy(&pending));
    if !text.trim().is_empty() {
        on_event(Event::Line(stream, text));
    }
}

/// Removes ANSI escape sequences (`\x1b[...X`).
pub fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_are_stripped() {
        assert_eq!(
            strip_escapes("\x1b[31mERROR\x1b[0m \x1b[2mstdgames\x1b[0m: x"),
            "ERROR stdgames: x"
        );
    }
}

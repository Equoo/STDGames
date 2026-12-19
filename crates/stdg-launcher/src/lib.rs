//! Game library and runtime API shared by the `stdgames` CLI and launcher UIs.
//!
//! [`library`] finds and reads game configs; [`metadata`] turns their optional
//! `[metadata]` section into what a UI shows (name, description, images);
//! [`projects`] lists 42 student game projects.
//!
//! The runtime's actions, as functions returning data:
//!
//! - [`storage`]: where each `[storage.NAME]` is and how much is used there;
//! - [`clients`]: start, stop and watch the clients games need (Steam,
//!   emulators...);
//! - [`downloads`]: the game server: installed and available games,
//!   install, update, uninstall;
//! - [`saves`]: a game's save profiles;
//! - [`steam`]: the Steam login and Steam Cloud syncs.
//!
//! Under them: [`plan`] resolves a game's launch plan with [`registry`] and
//! [`defaults`]; [`emulator`] ties ROM games to their emulator client;
//! [`paths`] is where the per-user data goes; [`server`] is the `STDGames`
//! server's address, the HTTP agent that reaches it, and its configs.
//!
//! Launching a game is not here: run `stdgames run --game <id> --mode <mode>`
//! as a subprocess (it owns the game's process and its signals).
//!
//! Like the CLI, everything reads configs relative to the working directory
//! (`games/`, `defaults/`...), then from the server's config cache and
//! `$STDG_CONFIG_DIR` ([`library::under_roots`]). Functions block: call them from a worker
//! thread. They return errors rather than print, and never read a terminal.
//! Long ones report progress through a callback, which may be called from
//! another thread, and take a cancel flag (`&AtomicBool`): set it from any
//! thread, and the call ends with an error [`is_cancelled`] tells.
//!
//! ```no_run
//! use stdg_launcher::library;
//!
//! let scan = library::scan(&library::default_game_dirs());
//! for game in &scan.games {
//!     println!("{}: {}", game.id, game.metadata.name);
//! }
//! ```

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub mod clients;
pub mod defaults;
pub mod downloads;
pub mod emulator;
pub mod library;
pub mod metadata;
pub mod paths;
pub mod plan;
pub mod projects;
pub mod registry;
pub mod saves;
pub mod server;
pub mod steam;
pub mod storage;

/// The error of a call stopped through its cancel flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("cancelled")]
pub struct Cancelled;

/// Whether `error` comes from a cancel flag (anywhere in its causes).
pub fn is_cancelled(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.is::<Cancelled>()
            || matches!(
                e.downcast_ref::<stdg_download::Error>(),
                Some(stdg_download::Error::Cancelled)
            )
    })
}

/// `timeout` from now; far away when that overflows.
pub(crate) fn deadline(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout)
        .or_else(|| now.checked_add(Duration::from_secs(u64::from(u32::MAX))))
        .unwrap_or(now)
}

/// Sleeps `duration`, or returns as soon as `cancel` is set.
pub(crate) fn sleep_unless_cancelled(
    duration: Duration,
    cancel: &AtomicBool,
) -> Result<(), Cancelled> {
    const STEP: Duration = Duration::from_millis(100);
    let deadline = deadline(duration);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(STEP));
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context as _;

    use super::*;

    #[test]
    fn cancellations_are_told_apart_through_context() {
        let err = anyhow::Error::from(Cancelled).context("starting steam");
        assert!(is_cancelled(&err));
        let err = Err::<(), _>(stdg_download::Error::Cancelled)
            .context("installing x")
            .expect_err("error");
        assert!(is_cancelled(&err));
        assert!(!is_cancelled(&anyhow::anyhow!("cancelled")));
    }

    #[test]
    fn huge_timeouts_do_not_overflow() {
        assert!(deadline(Duration::MAX) > Instant::now());
        let cancel = AtomicBool::new(true);
        assert_eq!(
            sleep_unless_cancelled(Duration::MAX, &cancel),
            Err(Cancelled)
        );
        let never = AtomicBool::new(false);
        assert_eq!(sleep_unless_cancelled(Duration::ZERO, &never), Ok(()));
    }
}

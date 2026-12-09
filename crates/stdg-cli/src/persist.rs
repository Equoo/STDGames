//! Runs `[persist]`: restore before the launch, copy back while and after it runs.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use stdg_core::ResolvedConfig;
use stdg_saves::persist;

/// One launch's kept files.
#[derive(Debug, Clone)]
pub(crate) struct Persist {
    dir: PathBuf,
    store: PathBuf,
    paths: Vec<String>,
    interval: u64,
}

impl Persist {
    pub(crate) fn new(config: &ResolvedConfig) -> anyhow::Result<Option<Self>> {
        let Some(p) = &config.persist else {
            return Ok(None);
        };
        let store = match &p.store {
            Some(store) => PathBuf::from(store),
            None => stdg_launcher::paths::data_home()
                .context("neither XDG_DATA_HOME nor HOME is set")?
                .join("stdgames/persist")
                .join(&config.game_id.0),
        };
        if let Ok(saves) = stdg_launcher::paths::saves_store()
            && store.starts_with(&saves)
        {
            // `saves export` archives would carry the logins.
            anyhow::bail!(
                "persist store {} is inside the save profiles ({})",
                store.display(),
                saves.display()
            );
        }
        Ok(Some(Self {
            dir: PathBuf::from(&p.dir),
            store,
            paths: p.paths.clone(),
            interval: p.interval,
        }))
    }

    #[expect(clippy::print_stdout, reason = "user-facing CLI output")]
    pub(crate) fn restore(&self) -> anyhow::Result<()> {
        persist::restore(&self.store, &self.dir)?;
        println!(
            "persist: {} -> {}",
            self.store.display(),
            self.dir.display()
        );
        Ok(())
    }

    pub(crate) fn save(&self) -> anyhow::Result<()> {
        let count = persist::snapshot(&self.dir, &self.paths, &self.store)?;
        tracing::debug!("persist: {count} files to {}", self.store.display());
        Ok(())
    }

    /// Copies every `interval` seconds until stopped.
    pub(crate) fn sync_in_background(&self) -> Syncing {
        let stop = Arc::new(AtomicBool::new(false));
        let persist = self.clone();
        let flag = Arc::clone(&stop);
        let handle = (self.interval > 0).then(|| {
            std::thread::spawn(move || {
                let mut next = Instant::now() + Duration::from_secs(persist.interval);
                while !flag.load(Ordering::Relaxed) {
                    if Instant::now() >= next {
                        if let Err(e) = persist.save() {
                            tracing::warn!("persist: {e:#}");
                        }
                        next = Instant::now() + Duration::from_secs(persist.interval);
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            })
        });
        Syncing { stop, handle }
    }
}

/// The background copy; `stop` waits for it.
#[derive(Debug)]
pub(crate) struct Syncing {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Syncing {
    pub(crate) fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle {
            let _ = handle.join();
        }
    }
}

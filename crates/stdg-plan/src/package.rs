//! `${package.NAME}`: files games share (Proton, a Steam API emulator), from the game server.

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeSet;

use stdg_core::LayerRef;

use crate::GlobalDefaults;

/// Resolves package names and remembers the ones asked for.
pub(crate) struct Packages<'a> {
    global: &'a GlobalDefaults,
    dir: OnceCell<Result<String, String>>,
    asked: RefCell<BTreeSet<String>>,
}

impl<'a> Packages<'a> {
    pub(crate) fn new(global: &'a GlobalDefaults) -> Self {
        Self {
            global,
            dir: OnceCell::new(),
            asked: RefCell::default(),
        }
    }

    /// The folder of package `name`, installed or not yet.
    pub(crate) fn get(&self, name: &str) -> Result<String, String> {
        // The game server's ids.
        let valid = !name.is_empty()
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
        if !valid {
            return Err(format!("bad package name {name:?}"));
        }
        let dir = self
            .dir
            .get_or_init(|| crate::expand_global(&self.global.download.dir, self.global))
            .as_ref()
            .map_err(|e| format!("[download] dir: {e}"))?;
        self.asked.borrow_mut().insert(name.to_string());
        Ok(format!("{dir}/{name}/current"))
    }

    /// The names asked for since the last call.
    pub(crate) fn take(&self) -> BTreeSet<String> {
        self.asked.take()
    }

    /// Of the names asked for since the last call, those the final `layers`
    /// use: a game's Proton replaces the default one, which is not needed.
    pub(crate) fn take_used<'l>(
        &self,
        layers: impl Iterator<Item = &'l LayerRef>,
    ) -> BTreeSet<String> {
        let params: Vec<&String> = layers.flat_map(|l| l.params.values()).collect();
        let mut asked = self.take();
        asked.retain(|name| {
            self.get(name)
                .is_ok_and(|path| params.iter().any(|p| p.contains(&path)))
        });
        asked
    }
}

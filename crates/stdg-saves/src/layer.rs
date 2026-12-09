//! The `saves` layer: game dir read-only, writes and saves in the profile.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use stdg_core::{
    BindMode, BindPurpose, Binding, CoreError, Diagnostic, LaunchCtx, Layer, LayerId, PathValue,
    SAVES_LAYER_ID, SessionGuard, Slot,
};

use crate::fs_util::copy_tree;
use crate::{GameSaves, Location, Os, PathContext, ProfileLock, ProfileName, SavesError, resolve};

/// Cloud sync around a launch, e.g. Steam Cloud.
pub trait CloudSync: Send + Sync + std::fmt::Debug {
    /// Brings cloud files into the profile before the game starts.
    fn pull(&self, files: &CloudFiles) -> Result<(), SavesError>;
    /// Sends the profile's changes back after the game exits.
    fn push(&self, files: &CloudFiles) -> Result<(), SavesError>;
}

/// The save files of one launch, as a cloud sync sees them.
#[derive(Debug, Clone)]
pub struct CloudFiles {
    /// The profile; a sync keeps its state here.
    pub profile_dir: PathBuf,
    /// What the game's paths stand for.
    pub cx: PathContext,
    /// Save dirs: as the game sees them, and where they are in the profile.
    pub dirs: Vec<(PathBuf, PathBuf)>,
}

/// The save dirs bound by a launch's `bindings`, for [`CloudFiles::dirs`].
pub fn save_dirs(bindings: &[Binding]) -> Vec<(PathBuf, PathBuf)> {
    bindings
        .iter()
        .filter(|b| b.purpose.0.starts_with(SAVES_PURPOSE))
        .filter_map(|b| match &b.source {
            PathValue::Translated { host, guest } => Some((guest.clone(), host.clone())),
            PathValue::Host(_) => None,
        })
        .collect()
}

/// The `purpose` of a save dir's binding starts with this.
const SAVES_PURPOSE: &str = "saves (";

/// Keeps the game dir read-only and binds the profile's save dirs.
#[derive(Debug)]
pub struct SavesLayer {
    /// The game dir, overlaid so writes land in the profile.
    pub game_root: PathBuf,
    /// `Direct` leaves the game dir as is.
    pub game_dir: stdg_core::GameDir,
    /// The OS the game runs as.
    pub os: Os,
    /// This game's profiles.
    pub saves: GameSaves,
    /// Where game-dir writes go (e.g. scratch space); `None` keeps them in the profile.
    pub root_store: Option<GameSaves>,
    /// The profile of this launch.
    pub profile: ProfileName,
    /// Save locations in Ludusavi syntax: manifest rules, then `[saves] paths`.
    pub rules: Vec<String>,
    /// `(path, lower)`: `lower` read-only under `path`, writes in `path`.
    pub overlays: Vec<(PathBuf, PathBuf)>,
    /// Shown as a preflight warning (e.g. no manifest index yet).
    pub notice: Option<String>,
    /// Steam Cloud sync; `None` until it is implemented.
    pub cloud: Option<Arc<dyn CloudSync>>,
}

/// One save dir bound from the profile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SaveBind {
    guest: PathBuf,
    store_rel: PathBuf,
    /// Under the game dir: the mount point is made in the overlay's upper dir.
    in_game_dir: bool,
}

/// Where the game dir's writes go.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Root {
    upper: PathBuf,
    work: PathBuf,
    /// Save dirs inside the game dir, bound from the profile.
    game_dir_binds: Vec<SaveBind>,
    /// Why writes stay in the profile although a root store is set.
    kept_in_profile: Option<String>,
}

impl SavesLayer {
    /// Profile root, or the root store plus the game dir's save dirs.
    fn root(&self, ctx: &LaunchCtx) -> Root {
        let in_profile = |kept_in_profile| Root {
            upper: self.saves.root_upper(&self.profile),
            work: self.saves.root_work(&self.profile),
            game_dir_binds: Vec::new(),
            kept_in_profile,
        };
        let Some(store) = &self.root_store else {
            return in_profile(None);
        };
        let old = self.saves.root_upper(&self.profile);
        if std::fs::read_dir(&old).is_ok_and(|mut d| d.next().is_some()) {
            return in_profile(Some(format!(
                "game-folder writes stay in the profile: {} has files from before \
                 (delete it to move them to scratch)",
                old.display()
            )));
        }
        let cx = PathContext::from_env(self.os, ctx.wine_prefix.clone());
        let mut binds = Vec::new();
        for rule in &self.rules {
            let Location::GameDir(parts) = resolve(rule, &cx) else {
                continue;
            };
            let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
            let guest = cx.join(&self.game_root, &parts);
            if parts.is_empty() || guest.exists() && !guest.is_dir() {
                return in_profile(Some(format!(
                    "game-folder writes stay in the profile: `{rule}` names files, \
                     only folders can be bound"
                )));
            }
            let rel = guest.strip_prefix(&self.game_root).unwrap_or(&guest);
            binds.push(SaveBind {
                store_rel: Path::new("base").join(rel),
                guest,
                in_game_dir: true,
            });
        }
        Root {
            upper: store.root_upper(&self.profile),
            work: store.root_work(&self.profile),
            game_dir_binds: binds,
            kept_in_profile: None,
        }
    }

    /// The dirs to bind, nested ones dropped since their parent covers them.
    fn binds(&self, ctx: &LaunchCtx, root: &Root) -> Vec<SaveBind> {
        let cx = PathContext::from_env(self.os, ctx.wine_prefix.clone());
        let mut binds: Vec<SaveBind> = root.game_dir_binds.clone();
        for rule in &self.rules {
            match resolve(rule, &cx) {
                Location::Bind { guest, store_rel } => binds.push(SaveBind {
                    guest,
                    store_rel,
                    in_game_dir: false,
                }),
                Location::GameDir(_) => {}
                Location::SteamCloud => {
                    tracing::debug!("{rule}: Steam Cloud files are not handled yet");
                }
                Location::Skipped(reason) => tracing::debug!("{rule}: skipped, {reason}"),
            }
        }
        binds.sort_by(|a, b| a.guest.cmp(&b.guest));
        let mut kept: Vec<SaveBind> = Vec::new();
        for bind in binds {
            if !kept.iter().any(|k| bind.guest.starts_with(&k.guest)) {
                kept.push(bind);
            }
        }
        kept
    }

    fn overlaid(&self) -> bool {
        self.game_dir == stdg_core::GameDir::Overlay
    }

    /// [`Self::root`]; with `Direct`, no game-dir binds and nothing in the profile.
    fn root_or_direct(&self, ctx: &LaunchCtx) -> Root {
        let mut root = self.root(ctx);
        if !self.overlaid() {
            root.game_dir_binds.clear();
        }
        root
    }

    fn failure(&self, e: &SavesError) -> CoreError {
        CoreError::LayerFailure {
            layer: self.id(),
            reason: e.to_string(),
        }
    }

    /// Creates the profile's dirs and the mount points.
    fn create_dirs(&self, root: &Root, binds: &[SaveBind]) -> Result<(), SavesError> {
        let overlay_dirs = self
            .overlays
            .iter()
            .flat_map(|(path, _)| [path.clone(), overlay_work(path)]);
        for dir in [root.upper.clone(), root.work.clone()]
            .into_iter()
            .chain(overlay_dirs)
        {
            std::fs::create_dir_all(&dir).map_err(SavesError::io("creating", &dir))?;
        }
        for bind in binds {
            let stored = self.saves.path_dir(&self.profile, &bind.store_rel);
            // An empty dir holds nothing yet, e.g. from a launch before the save existed.
            let unused = std::fs::read_dir(&stored).map_or(true, |mut d| d.next().is_none());
            if bind.in_game_dir {
                // Starts from what the game ships there.
                if unused && bind.guest.is_dir() {
                    copy_tree(&bind.guest, &stored)?;
                }
                std::fs::create_dir_all(&stored).map_err(SavesError::io("creating", &stored))?;
                let rel = bind
                    .guest
                    .strip_prefix(&self.game_root)
                    .unwrap_or(&bind.guest);
                let mount_point = root.upper.join(rel);
                std::fs::create_dir_all(&mount_point)
                    .map_err(SavesError::io("creating", &mount_point))?;
                continue;
            }
            if unused {
                // The default profile adopts saves made before the save manager.
                if self.profile.is_default() && bind.guest.is_dir() {
                    tracing::info!(
                        "adopting {} into profile {}",
                        bind.guest.display(),
                        self.profile
                    );
                    copy_tree(&bind.guest, &stored)?;
                } else {
                    std::fs::create_dir_all(&stored)
                        .map_err(SavesError::io("creating", &stored))?;
                }
            }
            std::fs::create_dir_all(&bind.guest)
                .map_err(SavesError::io("creating", &bind.guest))?;
        }
        Ok(())
    }
}

/// `<parent>/.<name>.work`: next to `path`, on the same filesystem.
fn overlay_work(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(Default::default, |n| n.to_string_lossy());
    path.with_file_name(format!(".{name}.work"))
}

/// Holds the profile lock while the game runs, then pushes to the cloud.
#[derive(Debug)]
struct ProfileGuard {
    cloud: Option<(Arc<dyn CloudSync>, CloudFiles)>,
    /// Released after the push, when the guard is dropped.
    _lock: Option<ProfileLock>,
}

impl SessionGuard for ProfileGuard {
    fn label(&self) -> &'static str {
        "saves-profile"
    }
}

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        if let Some((cloud, files)) = &self.cloud
            && let Err(e) = cloud.push(files)
        {
            tracing::error!("cloud push failed, the saves stay in the profile: {e}");
        }
    }
}

impl Layer for SavesLayer {
    fn id(&self) -> LayerId {
        LayerId(SAVES_LAYER_ID.to_string())
    }

    fn slot(&self) -> Slot {
        Slot::Saves
    }

    fn preflight(&self, ctx: &LaunchCtx) -> Result<(), Diagnostic> {
        let kept = self.overlaid().then(|| self.root(ctx).kept_in_profile);
        let notes: Vec<String> = self.notice.iter().cloned().chain(kept.flatten()).collect();
        if notes.is_empty() {
            Ok(())
        } else {
            Err(Diagnostic::warning(notes.join("; ")))
        }
    }

    fn container_needs(&self, ctx: &LaunchCtx) -> Vec<Binding> {
        let mut needs = Vec::new();
        let root = self.root_or_direct(ctx);
        if self.overlaid() {
            needs.push(Binding {
                source: PathValue::Host(self.game_root.clone()),
                mode: BindMode::Overlay {
                    upper: root.upper.clone(),
                    work: root.work.clone(),
                },
                purpose: BindPurpose(format!("saves-root ({})", self.profile)),
            });
        }
        for (path, lower) in self.overlays.iter().filter(|(_, l)| l.is_dir()) {
            needs.push(Binding {
                source: PathValue::Host(path.clone()),
                mode: BindMode::Overlay {
                    upper: path.clone(),
                    work: overlay_work(path),
                },
                purpose: BindPurpose("overlay".to_string()),
            });
            needs.push(Binding {
                source: PathValue::Translated {
                    host: lower.clone(),
                    guest: path.clone(),
                },
                mode: BindMode::OverlayLower,
                purpose: BindPurpose("overlay".to_string()),
            });
        }
        for bind in self.binds(ctx, &root) {
            needs.push(Binding {
                source: PathValue::Translated {
                    host: self.saves.path_dir(&self.profile, &bind.store_rel),
                    guest: bind.guest,
                },
                mode: BindMode::ReadWrite,
                purpose: BindPurpose(format!("{SAVES_PURPOSE}{})", bind.store_rel.display())),
            });
        }
        needs
    }

    fn prepare(&self, ctx: &mut LaunchCtx) -> Result<Box<dyn SessionGuard>, CoreError> {
        let mut lock = None;
        let mut cloud = None;
        if !ctx.is_dry_run() {
            lock = Some(
                self.saves
                    .lock(&self.profile)
                    .map_err(|e| self.failure(&e))?,
            );
            let root = self.root_or_direct(ctx);
            let binds = self.binds(ctx, &root);
            self.create_dirs(&root, &binds)
                .map_err(|e| self.failure(&e))?;
            if let Some(sync) = &self.cloud {
                let files = CloudFiles {
                    profile_dir: self.saves.profile_dir(&self.profile),
                    cx: PathContext::from_env(self.os, ctx.wine_prefix.clone()),
                    dirs: binds
                        .iter()
                        .map(|b| {
                            (
                                b.guest.clone(),
                                self.saves.path_dir(&self.profile, &b.store_rel),
                            )
                        })
                        .collect(),
                };
                // Offline, the game still starts; the push after it sorts out conflicts.
                if let Err(e) = sync.pull(&files) {
                    tracing::warn!("cloud pull failed, starting with the profile's saves: {e}");
                }
                cloud = Some((Arc::clone(sync), files));
            }
        }
        Ok(Box::new(ProfileGuard { cloud, _lock: lock }))
    }
}

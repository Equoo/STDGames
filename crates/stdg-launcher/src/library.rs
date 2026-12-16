//! Finding and reading game configs.
//!
//! Config dirs are looked up in three roots, the first holding a file
//! winning ([`lookup_paths`]): the working directory (a local override), the
//! server's config cache when a server is configured (see
//! [`crate::server::sync_configs`]), then `$STDG_CONFIG_DIR` (a bundle's own
//! configs, for a first or offline run).

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use stdg_core::{GameId, ModeId, PartialGameConfig};

use crate::{
    metadata::{Metadata, RawMetadata, Remote, SteamAppId},
    server::{CONFIG_ROOTS, ConfigCache, MetadataKey, MetadataServer},
};

/// Where game and client configs are looked up, in order. `examples/library`
/// (the launcher's demo library) comes last, so an id it shares with another
/// dir (`repo`, `mariokart8deluxe`, `supermariobros3`) keeps that dir's config.
/// The `examples/…` dirs are only a fallback ([`dirs_for`]).
pub const CONFIG_DIRS: [&str; 5] = [
    "games",
    "clients",
    "examples/games",
    "examples/clients",
    "examples/library",
];

/// The config dirs that hold games rather than clients, in lookup order.
pub const GAME_DIRS: [&str; 3] = ["games", "examples/games", "examples/library"];

/// Env var naming the last root for configs, searched after the working dir
/// and the server's cache.
pub const CONFIG_DIR_ENV: &str = "STDG_CONFIG_DIR";

/// `rel` under each root, in lookup order ([`lookup_paths`] with the server
/// cache when a server is configured, and `$STDG_CONFIG_DIR`).
pub fn under_roots(rel: &str) -> Vec<PathBuf> {
    let bundle = std::env::var_os(CONFIG_DIR_ENV)
        .filter(|r| !r.is_empty())
        .map(PathBuf::from);
    lookup_paths(rel, server_config_cache().as_deref(), bundle.as_deref())
}

/// The server's config cache ([`ConfigCache::default_dir`]) when a server
/// is configured; it need not exist yet.
pub fn server_config_cache() -> Option<PathBuf> {
    matches!(crate::server::address(), Ok(Some(_)))
        .then(ConfigCache::default_dir)
        .flatten()
}

/// `rel` in the working dir (a local override), then in `server_cache` when
/// `rel` is under a dir the server serves ([`CONFIG_ROOTS`]: not
/// `examples/…`), then in `bundle`.
pub fn lookup_paths(rel: &str, server_cache: Option<&Path>, bundle: Option<&Path>) -> Vec<PathBuf> {
    let served = rel
        .split('/')
        .next()
        .is_some_and(|root| CONFIG_ROOTS.contains(&root));
    let mut paths = vec![PathBuf::from(rel)];
    paths.extend(server_cache.filter(|_| served).map(|c| c.join(rel)));
    paths.extend(bundle.map(|b| b.join(rel)));
    paths
}

/// The real dir an `examples/…` dir stands in for.
fn example_of(rel: &str) -> Option<&'static str> {
    match rel {
        "examples/games" | "examples/library" => Some("games"),
        "examples/clients" => Some("clients"),
        "examples/emulators" => Some("emulators"),
        _ => None,
    }
}

/// `rel` under each root ([`under_roots`]). An `examples/…` dir is only a
/// fallback: it is left out as soon as its real dir (`games/`, `clients/`,
/// `emulators/`) holds a config under any root (working dir, server cache,
/// `$STDG_CONFIG_DIR`).
pub fn dirs_for(rel: &str) -> Vec<PathBuf> {
    if let Some(real) = example_of(rel)
        && any_config(&under_roots(real))
    {
        return Vec::new();
    }
    under_roots(rel)
}

/// Whether one of `dirs` holds a `*.toml` file.
fn any_config(dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|dir| {
        std::fs::read_dir(dir).is_ok_and(|mut entries| {
            entries.any(|e| {
                e.is_ok_and(|e| {
                    let path = e.path();
                    path.extension().is_some_and(|x| x == "toml") && path.is_file()
                })
            })
        })
    })
}

/// [`CONFIG_DIRS`] under each root, in lookup order ([`dirs_for`]).
pub fn config_dirs() -> Vec<PathBuf> {
    CONFIG_DIRS.iter().flat_map(|d| dirs_for(d)).collect()
}

/// [`GAME_DIRS`] under each root, in lookup order ([`dirs_for`]).
pub fn default_game_dirs() -> Vec<PathBuf> {
    GAME_DIRS.iter().flat_map(|d| dirs_for(d)).collect()
}

/// The first `<dir>/<id>.toml` that exists in [`config_dirs`].
pub fn find_config(game_id: &GameId) -> Option<PathBuf> {
    config_dirs()
        .into_iter()
        .map(|dir| dir.join(format!("{}.toml", game_id.0)))
        .find(|p| p.is_file())
}

/// A config that could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    /// The file or dir could not be read.
    #[error("reading {}", path.display())]
    Read {
        /// The file or dir.
        path: PathBuf,
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// The file is not a valid game config.
    #[error("parsing {}", path.display())]
    Parse {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: toml::de::Error,
    },
}

/// One game of the library.
#[derive(Debug, Clone)]
pub struct GameEntry {
    /// The config's file name without `.toml`.
    pub id: GameId,
    /// Where the config was read from.
    pub config_path: PathBuf,
    /// The config as written.
    pub config: PartialGameConfig,
    /// Display data.
    pub metadata: Metadata,
    /// How the server knows the game, if it can.
    pub metadata_key: Option<MetadataKey>,
}

impl GameEntry {
    /// Reads the game config at `path`. Values its `[metadata]` leaves out
    /// come from `server`'s cached metadata (no request is made: see
    /// [`MetadataServer::fetch`]); `None` means local only.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or parsed.
    pub fn load(path: &Path, server: Option<&MetadataServer>) -> Result<Self, LibraryError> {
        let id = GameId(
            path.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
        let raw = std::fs::read_to_string(path).map_err(|source| LibraryError::Read {
            path: path.to_owned(),
            source,
        })?;
        let parse_error = |source| LibraryError::Parse {
            path: path.to_owned(),
            source,
        };
        let config: PartialGameConfig = toml::from_str(&raw).map_err(parse_error)?;
        let section: MetadataSection = toml::from_str(&raw).map_err(parse_error)?;

        let app_id = config.app_id.as_deref().and_then(SteamAppId::parse);
        let config_dir = path.parent().unwrap_or(Path::new("."));
        let metadata_key = section.metadata.server_key(app_id);
        let cached = server.zip(metadata_key).and_then(|(s, key)| s.cached(key));
        let remote = match (server, &cached) {
            (None, _) => Remote::LocalOnly,
            (Some(_), Some(meta)) => Remote::Found(meta),
            (Some(_), None) => Remote::Missing,
        };
        let metadata = Metadata::resolve(&id, section.metadata, app_id, config_dir, remote);

        Ok(Self {
            id,
            config_path: path.to_owned(),
            config,
            metadata,
            metadata_key,
        })
    }

    /// Modes that can be launched, in config order (alphabetical).
    pub fn enabled_modes(&self) -> Vec<ModeId> {
        self.config
            .modes
            .iter()
            .flatten()
            .filter(|(_, mode)| mode.enabled != Some(false))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether this config is a client (Steam, an emulator...) rather than a game.
    pub fn is_client(&self) -> bool {
        self.config.client.is_some()
    }
}

/// Only the `[metadata]` table; the rest is the runtime's.
#[derive(Debug, Default, Deserialize)]
struct MetadataSection {
    #[serde(default)]
    metadata: RawMetadata,
}

/// The result of [`scan`]: every game read, and every config that failed.
#[derive(Debug, Default)]
pub struct Scan {
    /// Games sorted by display name.
    pub games: Vec<GameEntry>,
    /// Configs skipped because they could not be read.
    pub errors: Vec<LibraryError>,
}

/// [`scan_with`] the server in use ([`MetadataServer::current`]).
pub fn scan(dirs: &[PathBuf]) -> Scan {
    scan_with(dirs, MetadataServer::current().as_ref())
}

/// Reads every `*.toml` game config in `dirs`. Missing dirs are skipped, an
/// id found twice keeps its first dir's config (as [`find_config`] does),
/// and clients are left out. Metadata as in [`GameEntry::load`].
pub fn scan_with(dirs: &[PathBuf], server: Option<&MetadataServer>) -> Scan {
    let mut scan = Scan::default();
    let mut seen = BTreeSet::new();

    for dir in dirs.iter().filter(|d| d.is_dir()) {
        let paths = match config_files(dir) {
            Ok(paths) => paths,
            Err(source) => {
                scan.errors.push(LibraryError::Read {
                    path: dir.clone(),
                    source,
                });
                continue;
            }
        };
        for path in paths {
            match GameEntry::load(&path, server) {
                Ok(game) if game.is_client() => {}
                Ok(game) => {
                    if seen.insert(game.id.clone()) {
                        scan.games.push(game);
                    }
                }
                Err(error) => scan.errors.push(error),
            }
        }
    }

    scan.games
        .sort_by_cached_key(|g| g.metadata.name.to_lowercase());
    scan
}

fn config_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "toml") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write(dir: &Path, name: &str, content: &str) {
        fs::write(dir.join(name), content).unwrap();
    }

    #[test]
    fn local_files_win_over_the_server_cache_then_the_bundle() {
        let cache = Path::new("/data/config");
        let bundle = Path::new("/bundle/config");
        assert_eq!(
            lookup_paths("defaults/global.toml", Some(cache), Some(bundle)),
            [
                PathBuf::from("defaults/global.toml"),
                cache.join("defaults/global.toml"),
                bundle.join("defaults/global.toml"),
            ]
        );
        for served in [
            "games",
            "clients",
            "emulators",
            "defaults/runners/windows.toml",
        ] {
            assert_eq!(
                lookup_paths(served, Some(cache), None)[1],
                cache.join(served)
            );
        }
    }

    #[test]
    fn without_a_server_cache_the_order_is_unchanged() {
        let bundle = Path::new("/bundle/config");
        assert_eq!(
            lookup_paths("games", None, Some(bundle)),
            [PathBuf::from("games"), bundle.join("games")]
        );
        assert_eq!(lookup_paths("games", None, None), [PathBuf::from("games")]);
    }

    #[test]
    fn any_config_needs_a_toml_file() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [dir.path().join("missing"), dir.path().to_path_buf()];
        assert!(!any_config(&roots));
        std::fs::write(dir.path().join("notes.txt"), "").unwrap();
        std::fs::create_dir(dir.path().join("sub.toml")).unwrap();
        assert!(!any_config(&roots));
        std::fs::write(dir.path().join("repo.toml"), "").unwrap();
        assert!(any_config(&roots));
    }

    #[test]
    fn only_examples_dirs_stand_in_for_a_real_dir() {
        assert_eq!(example_of("examples/library"), Some("games"));
        assert_eq!(example_of("examples/clients"), Some("clients"));
        assert_eq!(example_of("examples/emulators"), Some("emulators"));
        assert_eq!(example_of("games"), None);
    }

    #[test]
    fn examples_are_never_looked_up_in_the_server_cache() {
        let cache = Path::new("/data/config");
        let bundle = Path::new("/bundle/config");
        assert_eq!(
            lookup_paths("examples/games", Some(cache), Some(bundle)),
            [
                PathBuf::from("examples/games"),
                bundle.join("examples/games")
            ]
        );
        assert_eq!(
            lookup_paths("gamesx/a.toml", Some(cache), None),
            [PathBuf::from("gamesx/a.toml")]
        );
    }

    #[test]
    fn scans_games_sorted_by_name_and_skips_clients() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "zeta.toml",
            "target = { kind = \"windows\" }\n[metadata]\nname = \"Alpha\"\n",
        );
        write(dir.path(), "beta.toml", "target = { kind = \"linux\" }\n");
        write(dir.path(), "steam.toml", "[client]\n");
        write(dir.path(), "notes.txt", "not a config");

        let scan = scan_with(&[dir.path().to_owned()], None);
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
        let names: Vec<_> = scan
            .games
            .iter()
            .map(|g| g.metadata.name.as_str())
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);
    }

    #[test]
    fn first_dir_wins_for_a_duplicated_id() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        write(first.path(), "repo.toml", "[metadata]\nname = \"Mine\"\n");
        write(
            second.path(),
            "repo.toml",
            "[metadata]\nname = \"Example\"\n",
        );

        let scan = scan_with(&[first.path().to_owned(), second.path().to_owned()], None);
        assert_eq!(scan.games.len(), 1);
        assert_eq!(scan.games[0].metadata.name, "Mine");
    }

    #[test]
    fn broken_configs_are_reported_without_hiding_the_others() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "ok.toml", "");
        write(dir.path(), "broken.toml", "target = [");
        write(dir.path(), "typo.toml", "[metadata]\nnmae = \"x\"\n");

        let scan = scan_with(
            &[dir.path().to_owned(), PathBuf::from("/does/not/exist")],
            None,
        );
        assert_eq!(scan.games.len(), 1);
        assert_eq!(scan.errors.len(), 2);
        assert!(
            scan.errors
                .iter()
                .all(|e| matches!(e, LibraryError::Parse { .. }))
        );
    }

    #[test]
    fn disabled_modes_are_not_launchable() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "g.toml",
            "[modes.steam]\nenabled = true\n[modes.off]\nenabled = false\n[modes.implicit]\n",
        );
        let game = GameEntry::load(&dir.path().join("g.toml"), None).unwrap();
        let modes: Vec<_> = game.enabled_modes().into_iter().map(|m| m.0).collect();
        assert_eq!(modes, ["implicit", "steam"]);
    }

    #[test]
    fn linux_targets_load_under_their_old_name_too() {
        for kind in ["linux", "native-linux"] {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                "a.toml",
                &format!("target = {{ kind = \"{kind}\" }}\n"),
            );
            let scan = scan_with(&[dir.path().to_owned()], None);
            assert!(scan.errors.is_empty(), "{:?}", scan.errors);
            assert_eq!(scan.games.len(), 1);
        }
    }

    #[test]
    fn server_metadata_comes_from_the_cache_by_steam_or_igdb_id() {
        use crate::server::{Lang, MetadataCache, ServerUrl};

        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        for (client, id) in [("steam", 42), ("igdb", 7)] {
            fs::create_dir_all(cache.join(client)).unwrap();
            fs::write(
                cache.join(format!("{client}/{id}.english.json")),
                format!("{{\"name\": \"{client} name\", \"cover\": \"/cdn/c.jpg\"}}"),
            )
            .unwrap();
        }
        write(dir.path(), "a.toml", "app_id = \"42\"\n");
        write(dir.path(), "b.toml", "[metadata]\nigdb_id = 7\n");
        write(dir.path(), "c.toml", "app_id = \"1\"\n");
        let server = MetadataServer {
            url: ServerUrl::try_from("https://srv").unwrap(),
            lang: Lang::default(),
            cache: Some(MetadataCache::new(cache)),
        };

        let scan = scan_with(&[dir.path().to_owned()], Some(&server));
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
        let found: Vec<_> = scan
            .games
            .iter()
            .map(|g| (g.id.0.as_str(), g.metadata.name.as_str()))
            .collect();
        assert_eq!(found, [("c", "C"), ("b", "igdb name"), ("a", "steam name")]);
        assert_eq!(
            scan.games[2].metadata.images.cover,
            Some(crate::metadata::ImageSource::Url(
                "https://srv/cdn/c.jpg".to_owned()
            ))
        );
        // Not cached yet: no Steam assets either while a server is configured.
        assert_eq!(scan.games[0].metadata.images.cover, None);
    }
}

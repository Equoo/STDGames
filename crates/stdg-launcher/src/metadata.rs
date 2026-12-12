//! The optional `[metadata]` section of a game config: what a UI displays.
//!
//! The runtime ignores this section. Each value left out comes from the
//! server's metadata of the game ([`crate::server`]), found by its numeric
//! `app_id` (Steam) or its `igdb_id`. With no server configured, missing
//! images fall back to Steam's public store assets instead, when the game has
//! a numeric `app_id`.
//!
//! ```toml
//! [metadata]
//! name = "R.E.P.O."
//! short_description = "Online co-op horror."
//! tags = ["Co-op", "Horror"]
//! cover = "art/repo-cover.jpg"        # relative to the config's dir
//! hero = "https://example.org/hero.jpg"
//! screenshots = ["art/shot-1.jpg"]
//! movies = ["art/gameplay.webm"]      # anything ffmpeg plays
//! igdb_id = 1234                      # non-Steam games, for the server
//! ```

use std::path::{Path, PathBuf};

use serde::Deserialize;
use stdg_core::GameId;

use crate::server::{MetadataClient, MetadataKey, RemoteMetadata};

const STEAM_ASSETS: &str = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps";

/// The section as written in the config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawMetadata {
    /// Display name; defaults to the game id, prettified.
    pub name: Option<String>,
    /// One line shown on cards.
    pub short_description: Option<String>,
    /// Full description shown on the game page.
    pub description: Option<String>,
    /// Genres and labels, used as filters.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Small square icon.
    pub icon: Option<String>,
    /// Portrait cover (Steam's 600×900).
    pub cover: Option<String>,
    /// Landscape capsule (Steam's 460×215 header).
    pub header: Option<String>,
    /// Wide background of the game page.
    pub hero: Option<String>,
    /// Transparent logo drawn over the hero.
    pub logo: Option<String>,
    /// Screenshots, in display order.
    #[serde(default)]
    pub screenshots: Vec<String>,
    /// Videos (files or URLs ffmpeg can read: `.webm`, `.mp4`, HLS), in
    /// display order.
    #[serde(default)]
    pub movies: Vec<String>,
    /// The game's IGDB id: how the server finds a game without a Steam `app_id`.
    pub igdb_id: Option<u32>,
}

impl RawMetadata {
    /// How the server knows the game: its Steam `app_id`, else its `igdb_id`.
    pub fn server_key(&self, app_id: Option<SteamAppId>) -> Option<MetadataKey> {
        app_id
            .map(|SteamAppId(id)| MetadataKey {
                client: MetadataClient::Steam,
                id,
            })
            .or_else(|| {
                self.igdb_id.map(|id| MetadataKey {
                    client: MetadataClient::Igdb,
                    id,
                })
            })
    }
}

/// What the server gives for the values a config leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote<'a> {
    /// No server configured: Steam's public assets fill in missing images.
    LocalOnly,
    /// A server is configured but has nothing for the game (yet).
    Missing,
    /// The server's metadata of the game.
    Found(&'a RemoteMetadata),
}

/// Where an image comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImageSource {
    /// Downloaded over HTTP(S).
    Url(String),
    /// A local file.
    File(PathBuf),
}

/// Every image a game may have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Images {
    /// Small square icon.
    pub icon: Option<ImageSource>,
    /// Portrait cover.
    pub cover: Option<ImageSource>,
    /// Landscape capsule.
    pub header: Option<ImageSource>,
    /// Wide background.
    pub hero: Option<ImageSource>,
    /// Transparent logo.
    pub logo: Option<ImageSource>,
    /// Screenshots.
    pub screenshots: Vec<ImageSource>,
}

/// A trailer or gameplay video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Movie {
    /// The video: a URL or a local file.
    pub source: ImageSource,
    /// Its still image, when there is one.
    pub thumbnail: Option<ImageSource>,
}

/// Display data of a game, with every fallback applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    /// Display name.
    pub name: String,
    /// One line shown on cards.
    pub short_description: Option<String>,
    /// Full description.
    pub description: Option<String>,
    /// Genres and labels.
    pub tags: Vec<String>,
    /// Images.
    pub images: Images,
    /// Videos.
    pub movies: Vec<Movie>,
}

/// A Steam app id: only digits, so it is safe in a URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SteamAppId(pub u32);

impl SteamAppId {
    /// Parses a config's `app_id`; `None` when it is not a number.
    pub fn parse(app_id: &str) -> Option<Self> {
        app_id.trim().parse().ok().map(Self)
    }

    fn asset(self, file: &str) -> ImageSource {
        ImageSource::Url(format!("{STEAM_ASSETS}/{}/{file}", self.0))
    }
}

impl Metadata {
    /// Applies the fallbacks to `raw`, value by value: the config's value,
    /// else `remote`'s, else (local only) Steam's public assets for images,
    /// and the prettified id for the name. Relative image paths are resolved
    /// against `config_dir`.
    pub fn resolve(
        id: &GameId,
        raw: RawMetadata,
        app_id: Option<SteamAppId>,
        config_dir: &Path,
        remote: Remote<'_>,
    ) -> Self {
        let server = match remote {
            Remote::Found(meta) => Some(meta),
            Remote::LocalOnly | Remote::Missing => None,
        };
        let steam = match remote {
            Remote::LocalOnly => app_id,
            Remote::Missing | Remote::Found(_) => None,
        };
        let text = |value: Option<String>, field: fn(&RemoteMetadata) -> &Option<String>| {
            value.or_else(|| server.and_then(|m| field(m).clone()))
        };
        let image = |value: Option<String>,
                     field: fn(&RemoteMetadata) -> &Option<String>,
                     steam_file: Option<&str>| {
            value
                .map(|v| image_source(v, config_dir))
                .or_else(|| server.and_then(|m| field(m).clone()).map(ImageSource::Url))
                .or_else(|| {
                    steam
                        .zip(steam_file)
                        .map(|(app_id, file)| app_id.asset(file))
                })
        };
        let list = |value: Vec<String>, field: fn(&RemoteMetadata) -> &Vec<String>| {
            if value.is_empty() {
                server.map(|m| field(m).clone()).unwrap_or_default()
            } else {
                value
            }
        };

        let screenshots = if raw.screenshots.is_empty() {
            server
                .map(|m| {
                    m.screenshots
                        .iter()
                        .cloned()
                        .map(ImageSource::Url)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            raw.screenshots
                .into_iter()
                .map(|s| image_source(s, config_dir))
                .collect()
        };

        let movies = if raw.movies.is_empty() {
            server
                .map(|m| {
                    m.movies
                        .iter()
                        .filter(|movie| !movie.url.is_empty())
                        .map(|movie| Movie {
                            source: ImageSource::Url(movie.url.clone()),
                            thumbnail: movie.thumbnail.clone().map(ImageSource::Url),
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            raw.movies
                .into_iter()
                .map(|m| Movie {
                    source: image_source(m, config_dir),
                    thumbnail: None,
                })
                .collect()
        };

        Self {
            name: text(raw.name, |m| &m.name).unwrap_or_else(|| prettify(&id.0)),
            short_description: text(raw.short_description, |m| &m.short_description),
            description: text(raw.description, |m| &m.description),
            tags: list(raw.tags, |m| &m.tags),
            images: Images {
                // Steam has no stable URL for the icon.
                icon: image(raw.icon, |m| &m.icon, None),
                cover: image(raw.cover, |m| &m.cover, Some("library_600x900.jpg")),
                header: image(raw.header, |m| &m.header, Some("header.jpg")),
                hero: image(raw.hero, |m| &m.hero, Some("library_hero.jpg")),
                logo: image(raw.logo, |m| &m.logo, Some("logo.png")),
                screenshots,
            },
            movies,
        }
    }
}

fn image_source(value: String, config_dir: &Path) -> ImageSource {
    if value.starts_with("https://") || value.starts_with("http://") {
        ImageSource::Url(value)
    } else {
        ImageSource::File(config_dir.join(value))
    }
}

/// `"hollow_knight-silksong"` → `"Hollow Knight Silksong"`.
fn prettify(id: &str) -> String {
    id.split(['-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> GameId {
        GameId(s.to_owned())
    }

    #[test]
    fn prettifies_ids_on_dashes_and_underscores() {
        assert_eq!(prettify("hollow_knight-silksong"), "Hollow Knight Silksong");
        assert_eq!(prettify("repo"), "Repo");
        assert_eq!(prettify("--"), "");
    }

    #[test]
    fn steam_app_id_rejects_non_numbers() {
        assert_eq!(SteamAppId::parse("3241660"), Some(SteamAppId(3_241_660)));
        assert_eq!(SteamAppId::parse("../evil"), None);
        assert_eq!(SteamAppId::parse(""), None);
    }

    #[test]
    fn falls_back_to_steam_assets_and_prettified_name() {
        let meta = Metadata::resolve(
            &id("repo"),
            RawMetadata::default(),
            Some(SteamAppId(3_241_660)),
            Path::new("/cfg"),
            Remote::LocalOnly,
        );
        assert_eq!(meta.name, "Repo");
        assert_eq!(
            meta.images.cover,
            Some(ImageSource::Url(format!(
                "{STEAM_ASSETS}/3241660/library_600x900.jpg"
            )))
        );
        assert_eq!(meta.images.icon, None);
    }

    #[test]
    fn explicit_values_win_and_relative_files_follow_the_config() {
        let raw = RawMetadata {
            name: Some("R.E.P.O.".to_owned()),
            cover: Some("art/cover.jpg".to_owned()),
            hero: Some("https://example.org/hero.jpg".to_owned()),
            screenshots: vec!["/abs/shot.png".to_owned()],
            ..RawMetadata::default()
        };
        let meta = Metadata::resolve(
            &id("repo"),
            raw,
            Some(SteamAppId(1)),
            Path::new("/cfg"),
            Remote::LocalOnly,
        );
        assert_eq!(meta.name, "R.E.P.O.");
        assert_eq!(
            meta.images.cover,
            Some(ImageSource::File(PathBuf::from("/cfg/art/cover.jpg")))
        );
        assert_eq!(
            meta.images.hero,
            Some(ImageSource::Url("https://example.org/hero.jpg".to_owned()))
        );
        assert_eq!(
            meta.images.screenshots,
            vec![ImageSource::File(PathBuf::from("/abs/shot.png"))]
        );
    }

    #[test]
    fn no_app_id_means_no_fallback_images() {
        let meta = Metadata::resolve(
            &id("rom"),
            RawMetadata::default(),
            None,
            Path::new("/"),
            Remote::LocalOnly,
        );
        assert_eq!(meta.images, Images::default());
    }

    fn server_meta() -> RemoteMetadata {
        RemoteMetadata {
            name: Some("R.E.P.O. (server)".to_owned()),
            short_description: Some("From the server.".to_owned()),
            tags: vec!["Horror".to_owned()],
            icon: Some("https://srv/cdn/icon.jpg".to_owned()),
            cover: Some("https://srv/cdn/cover.jpg".to_owned()),
            hero: Some("https://srv/cdn/hero.jpg".to_owned()),
            screenshots: vec!["https://srv/cdn/s1.jpg".to_owned()],
            movies: vec![
                crate::server::RemoteMovie {
                    url: "https://video/t.m3u8".to_owned(),
                    thumbnail: Some("https://srv/cdn/t.jpg".to_owned()),
                },
                // Never downloaded by an old server: dropped.
                crate::server::RemoteMovie::default(),
            ],
            ..RemoteMetadata::default()
        }
    }

    #[test]
    fn movies_come_from_the_config_else_the_server() {
        let server = server_meta();
        let resolve = |raw| {
            Metadata::resolve(
                &id("repo"),
                raw,
                None,
                Path::new("/cfg"),
                Remote::Found(&server),
            )
        };
        assert_eq!(
            resolve(RawMetadata::default()).movies,
            [Movie {
                source: url("https://video/t.m3u8"),
                thumbnail: Some(url("https://srv/cdn/t.jpg")),
            }]
        );
        let raw = RawMetadata {
            movies: vec!["art/gameplay.webm".to_owned()],
            ..RawMetadata::default()
        };
        assert_eq!(
            resolve(raw).movies,
            [Movie {
                source: ImageSource::File(PathBuf::from("/cfg/art/gameplay.webm")),
                thumbnail: None,
            }]
        );
    }

    fn url(s: &str) -> ImageSource {
        ImageSource::Url(s.to_owned())
    }

    #[test]
    fn config_values_win_over_the_server() {
        let raw = RawMetadata {
            name: Some("Mine".to_owned()),
            tags: vec!["Co-op".to_owned()],
            cover: Some("art/cover.jpg".to_owned()),
            screenshots: vec!["art/s.png".to_owned()],
            ..RawMetadata::default()
        };
        let server = server_meta();
        let meta = Metadata::resolve(
            &id("repo"),
            raw,
            Some(SteamAppId(1)),
            Path::new("/cfg"),
            Remote::Found(&server),
        );
        assert_eq!(meta.name, "Mine");
        assert_eq!(meta.tags, ["Co-op"]);
        assert_eq!(
            meta.images.cover,
            Some(ImageSource::File(PathBuf::from("/cfg/art/cover.jpg")))
        );
        assert_eq!(
            meta.images.screenshots,
            [ImageSource::File(PathBuf::from("/cfg/art/s.png"))]
        );
        // Left out of the config: the server's.
        assert_eq!(meta.short_description.as_deref(), Some("From the server."));
        assert_eq!(meta.images.hero, Some(url("https://srv/cdn/hero.jpg")));
    }

    #[test]
    fn server_values_fill_in_and_steam_assets_are_not_used() {
        let server = server_meta();
        let meta = Metadata::resolve(
            &id("repo"),
            RawMetadata::default(),
            Some(SteamAppId(1)),
            Path::new("/cfg"),
            Remote::Found(&server),
        );
        assert_eq!(meta.name, "R.E.P.O. (server)");
        assert_eq!(meta.tags, ["Horror"]);
        assert_eq!(meta.images.icon, Some(url("https://srv/cdn/icon.jpg")));
        assert_eq!(meta.images.cover, Some(url("https://srv/cdn/cover.jpg")));
        assert_eq!(meta.images.screenshots, [url("https://srv/cdn/s1.jpg")]);
        // The server has no header or logo: none, not Steam's.
        assert_eq!(meta.images.header, None);
        assert_eq!(meta.images.logo, None);
        assert_eq!(meta.description, None);
    }

    #[test]
    fn a_configured_server_without_metadata_skips_steam_assets() {
        let meta = Metadata::resolve(
            &id("repo"),
            RawMetadata::default(),
            Some(SteamAppId(1)),
            Path::new("/cfg"),
            Remote::Missing,
        );
        assert_eq!(meta.name, "Repo");
        assert_eq!(meta.images, Images::default());
    }

    #[test]
    fn the_server_knows_games_by_steam_id_then_igdb_id() {
        let steam = MetadataKey {
            client: MetadataClient::Steam,
            id: 5,
        };
        let igdb = MetadataKey {
            client: MetadataClient::Igdb,
            id: 9,
        };
        let with_igdb = RawMetadata {
            igdb_id: Some(9),
            ..RawMetadata::default()
        };
        assert_eq!(with_igdb.server_key(Some(SteamAppId(5))), Some(steam));
        assert_eq!(with_igdb.server_key(None), Some(igdb));
        assert_eq!(RawMetadata::default().server_key(None), None);
    }
}

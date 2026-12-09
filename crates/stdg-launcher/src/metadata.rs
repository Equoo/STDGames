//! The optional `[metadata]` section of a game config: what a UI displays.
//!
//! The runtime ignores this section. Missing images fall back to Steam's
//! public store assets when the game has a numeric `app_id`.
//!
//! ```toml
//! [metadata]
//! name = "R.E.P.O."
//! short_description = "Online co-op horror."
//! tags = ["Co-op", "Horror"]
//! cover = "art/repo-cover.jpg"        # relative to the config's dir
//! hero = "https://example.org/hero.jpg"
//! ```

use std::path::{Path, PathBuf};

use serde::Deserialize;
use stdg_core::GameId;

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
    /// Applies the fallbacks to `raw`. Relative image paths are resolved
    /// against `config_dir`.
    pub fn resolve(
        id: &GameId,
        raw: RawMetadata,
        app_id: Option<SteamAppId>,
        config_dir: &Path,
    ) -> Self {
        let image = |value: Option<String>, steam_file: Option<&str>| {
            value.map(|v| image_source(v, config_dir)).or_else(|| {
                app_id
                    .zip(steam_file)
                    .map(|(app_id, file)| app_id.asset(file))
            })
        };

        Self {
            name: raw.name.unwrap_or_else(|| prettify(&id.0)),
            short_description: raw.short_description,
            description: raw.description,
            tags: raw.tags,
            images: Images {
                // Steam has no stable URL for the icon.
                icon: image(raw.icon, None),
                cover: image(raw.cover, Some("library_600x900.jpg")),
                header: image(raw.header, Some("header.jpg")),
                hero: image(raw.hero, Some("library_hero.jpg")),
                logo: image(raw.logo, Some("logo.png")),
                screenshots: raw
                    .screenshots
                    .into_iter()
                    .map(|s| image_source(s, config_dir))
                    .collect(),
            },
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
        let meta = Metadata::resolve(&id("repo"), raw, Some(SteamAppId(1)), Path::new("/cfg"));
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
        let meta = Metadata::resolve(&id("rom"), RawMetadata::default(), None, Path::new("/"));
        assert_eq!(meta.images, Images::default());
    }
}

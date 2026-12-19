//! 42 student game projects: what the Projects page lists.
//!
//! One TOML file per project in `projects/`, served by the `STDGames` server
//! like the game configs (and synced into the same cache), or kept locally:
//! the dirs are looked up as configs are ([`crate::library::under_roots`]).
//! A project linked to a game config (`game`) can be played from the page.
//!
//! ```toml
//! # projects/cub3d-doom.toml
//! name = "Cub3D Doom"
//! description = "A raycaster in the spirit of the 90s shooters."
//! authors = ["jdoe", "asmith"]           # 42 logins
//! campus = "Paris"
//! year = 2025
//! tags = ["Raycasting", "C"]
//! repo = "https://github.com/jdoe/cub3d"
//! cover = "art/cub3d.png"                # relative to the file's dir, or a URL
//! game = "cub3d-doom"                    # a game config's id: Play
//! ```

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{library::LibraryError, metadata::ImageSource};

/// The dir projects are read from, under each config root.
pub const PROJECTS_DIR: &str = "projects";

/// A project file as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawProject {
    /// Display name; defaults to the file name.
    pub name: Option<String>,
    /// A few lines on what it is.
    pub description: Option<String>,
    /// The students' 42 logins.
    #[serde(default)]
    pub authors: Vec<String>,
    /// The 42 campus it was made at.
    pub campus: Option<String>,
    /// The year it was made.
    pub year: Option<u16>,
    /// Genres, languages, labels.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Its source: an `https://` URL.
    pub repo: Option<String>,
    /// A 16:9 picture: a URL, or a file relative to the project's dir.
    pub cover: Option<String>,
    /// The id of the game config that plays it.
    pub game: Option<String>,
}

/// One project, ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// The file name without `.toml`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// What it is.
    pub description: Option<String>,
    /// 42 logins.
    pub authors: Vec<String>,
    /// The campus.
    pub campus: Option<String>,
    /// The year.
    pub year: Option<u16>,
    /// Tags.
    pub tags: Vec<String>,
    /// The source's URL (`http(s)://` only).
    pub repo: Option<String>,
    /// The picture.
    pub cover: Option<ImageSource>,
    /// The game config that plays it.
    pub game: Option<String>,
    /// Where it was read from.
    pub path: PathBuf,
}

impl Project {
    /// Reads the project file at `path`.
    ///
    /// # Errors
    ///
    /// When it cannot be read or parsed.
    pub fn load(path: &Path) -> Result<Self, LibraryError> {
        let raw = std::fs::read_to_string(path).map_err(|source| LibraryError::Read {
            path: path.to_owned(),
            source,
        })?;
        let raw: RawProject = toml::from_str(&raw).map_err(|source| LibraryError::Parse {
            path: path.to_owned(),
            source,
        })?;
        let id = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = path.parent().unwrap_or(Path::new("."));
        Ok(Self::resolve(id, raw, dir, path))
    }

    fn resolve(id: String, raw: RawProject, dir: &Path, path: &Path) -> Self {
        let text = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let cover = text(raw.cover).map(|c| {
            if is_web_url(&c) {
                ImageSource::Url(c)
            } else {
                ImageSource::File(dir.join(c))
            }
        });
        Self {
            name: text(raw.name).unwrap_or_else(|| id.clone()),
            id,
            description: text(raw.description),
            authors: raw.authors,
            campus: text(raw.campus),
            year: raw.year,
            tags: raw.tags,
            // Opened with xdg-open: never a local file or another scheme.
            repo: text(raw.repo).filter(|r| is_web_url(r)),
            cover,
            game: text(raw.game),
            path: path.to_owned(),
        }
    }
}

fn is_web_url(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

/// The result of [`scan`].
#[derive(Debug, Default)]
pub struct Scan {
    /// Projects sorted by name.
    pub projects: Vec<Project>,
    /// Files skipped because they could not be read.
    pub errors: Vec<LibraryError>,
}

/// [`PROJECTS_DIR`] under each config root, in lookup order.
pub fn default_dirs() -> Vec<PathBuf> {
    crate::library::under_roots(PROJECTS_DIR)
}

/// Reads every `*.toml` in `dirs`. Missing dirs are skipped; an id found
/// twice keeps its first dir's file.
pub fn scan(dirs: &[PathBuf]) -> Scan {
    let mut scan = Scan::default();
    let mut seen = BTreeSet::new();
    for dir in dirs.iter().filter(|d| d.is_dir()) {
        let paths = match toml_files(dir) {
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
            match Project::load(&path) {
                Ok(project) => {
                    if seen.insert(project.id.clone()) {
                        scan.projects.push(project);
                    }
                }
                Err(error) => scan.errors.push(error),
            }
        }
    }
    scan.projects.sort_by_cached_key(|p| p.name.to_lowercase());
    scan
}

fn toml_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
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

    #[test]
    fn reads_projects_and_resolves_their_cover() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("cub3d.toml"),
            r#"
name = "Cub3D Doom"
authors = ["jdoe", "asmith"]
campus = "Paris"
year = 2025
repo = "https://github.com/jdoe/cub3d"
cover = "art/cub3d.png"
game = "cub3d-doom"
"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("so_long.toml"),
            "cover = \"https://example.org/so_long.jpg\"\n",
        )
        .unwrap();

        let scan = scan(&[dir.path().to_owned()]);
        assert!(scan.errors.is_empty(), "{:?}", scan.errors);
        assert_eq!(scan.projects.len(), 2, "{:?}", scan.projects);
        let (cub3d, so_long) = (&scan.projects[0], &scan.projects[1]);
        assert_eq!(cub3d.name, "Cub3D Doom");
        assert_eq!(cub3d.authors, ["jdoe", "asmith"]);
        assert_eq!(cub3d.year, Some(2025));
        assert_eq!(cub3d.game.as_deref(), Some("cub3d-doom"));
        assert_eq!(
            cub3d.cover,
            Some(ImageSource::File(dir.path().join("art/cub3d.png")))
        );
        assert_eq!(so_long.name, "so_long");
        assert_eq!(
            so_long.cover,
            Some(ImageSource::Url("https://example.org/so_long.jpg".into()))
        );
    }

    #[test]
    fn the_first_dir_wins_and_bad_files_are_reported() {
        let local = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        fs::write(local.path().join("a.toml"), "name = \"Local\"\n").unwrap();
        fs::write(cache.path().join("a.toml"), "name = \"Server\"\n").unwrap();
        fs::write(cache.path().join("b.toml"), "nope = 1\n").unwrap();

        let scan = scan(&[local.path().to_owned(), cache.path().to_owned()]);
        assert_eq!(scan.projects.len(), 1);
        assert_eq!(scan.projects[0].name, "Local");
        assert_eq!(scan.errors.len(), 1);
    }

    #[test]
    fn only_web_links_are_kept_as_repos() {
        for (repo, kept) in [
            ("https://github.com/a/b", true),
            ("http://git.example.org/b", true),
            ("file:///etc/passwd", false),
            ("/home/me/repo", false),
        ] {
            let raw = RawProject {
                repo: Some(repo.into()),
                ..RawProject::default()
            };
            let project =
                Project::resolve("x".into(), raw, Path::new("/p"), Path::new("/p/x.toml"));
            assert_eq!(project.repo.is_some(), kept, "{repo}");
        }
    }
}

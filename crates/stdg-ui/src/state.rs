//! The library behind the UI: games, favorites, sort, tag filter, search,
//! picks. Every change rebuilds the (small) Slint models.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use slint::{
    Color, ComponentHandle as _, Image, Model as _, ModelRc, SharedString, Timer, VecModel,
};
use stdg_core::target::TargetKind;
use stdg_launcher::{
    library,
    metadata::ImageSource,
    projects::{self, Project},
    server::{self, MetadataError, MetadataServer},
};

use crate::{AppWindow, Chip, GameDetail, GameItem, Nav, ProjectItem, Store, Theme, actions};
use crate::{clipboard, gallery, images, prefs};
/// Tags shown before "+N more".
const TOP_TAGS: usize = 11;
/// The design's placeholder tints, cycled by position.
const TINTS: [u32; 12] = [
    0x17336F, 0x5C165B, 0x28076E, 0x3D0E36, 0x1F2A55, 0x4A1450, 0x22105E, 0x0F2A4F, 0x3A1350,
    0x18225C, 0x51124A, 0x2A0B5E,
];

struct Entry {
    game: library::GameEntry,
    name: String,
    tags: Vec<String>,
    item: GameItem,
    detail: GameDetail,
}

/// A 42 student project of the Projects page.
struct ProjectEntry {
    project: Project,
    item: ProjectItem,
}

/// Whose art a download is for.
enum ArtOf {
    Game(String),
    Project(String),
}

impl std::fmt::Display for ArtOf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Game(id) => write!(f, "{id}"),
            Self::Project(id) => write!(f, "project {id}"),
        }
    }
}

#[derive(Default)]
pub struct State {
    /// `stdg_launcher::library::default_game_dirs()`: where the runtime looks too.
    dirs: Vec<PathBuf>,
    /// Where metadata missing from configs comes from; `None`: local only.
    server: Option<MetadataServer>,
    entries: Vec<Entry>,
    /// `projects/` under each config root.
    project_dirs: Vec<PathBuf>,
    projects: Vec<ProjectEntry>,
    favorites: BTreeSet<String>,
    descending: bool,
    tag: Option<String>,
    all_tags: bool,
    search: String,
    current: Option<usize>,
    featured: usize,
    picks: Vec<usize>,
    seed: u64,
}

/// Games under Home's "More picks".
const PICKS: usize = 5;

impl State {
    fn load() -> Self {
        let mut state = Self {
            seed: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64 | 1),
            dirs: library::default_game_dirs(),
            project_dirs: projects::default_dirs(),
            server: MetadataServer::current(),
            ..Self::default()
        };
        let prefs = prefs::load();
        state.favorites = prefs.favorites;
        state.rescan();
        state
    }

    /// Reads the library again; the open game stays open (by id) if it is
    /// still there.
    fn rescan(&mut self) {
        let current = self.current.map(|i| self.entries[i].item.id.clone());
        let featured = self.entries.get(self.featured).map(|e| e.item.id.clone());
        let picks: Vec<SharedString> = self
            .picks
            .iter()
            .filter_map(|&i| self.entries.get(i).map(|e| e.item.id.clone()))
            .collect();
        let scan = library::scan_with(&self.dirs, self.server.as_ref());
        for error in &scan.errors {
            eprintln!("skipped config: {error}");
        }
        self.entries = scan
            .games
            .into_iter()
            .enumerate()
            .map(|(i, game)| entry(i, game))
            .collect();
        let find = |id: Option<SharedString>| {
            id.and_then(|id| self.entries.iter().position(|e| e.item.id == id))
        };
        self.current = find(current);
        // Out of range: drawn again below.
        self.featured = find(featured).unwrap_or(usize::MAX);
        self.picks = picks.into_iter().filter_map(|id| find(Some(id))).collect();
        // Also once the server's configs arrive: on the first launch, there
        // was nothing to draw from until then.
        if self.picks.len() < PICKS.min(self.entries.len().saturating_sub(1))
            || self.featured >= self.entries.len()
        {
            self.reshuffle();
        }

        let scan = projects::scan(&self.project_dirs);
        for error in &scan.errors {
            eprintln!("skipped project: {error}");
        }
        self.projects = scan
            .projects
            .into_iter()
            .enumerate()
            .map(|(i, project)| project_entry(i, project))
            .collect();
    }

    /// Missing remote art: `(whose, url, cache file)`.
    fn missing_art(&self) -> Vec<(ArtOf, String, PathBuf)> {
        let Some(dir) = cache_dir() else {
            return Vec::new();
        };
        let games = self.entries.iter().flat_map(|e| {
            let images = &e.game.metadata.images;
            [&images.header, &images.hero, &images.cover, &images.logo]
                .into_iter()
                .flatten()
                .map(|source| (ArtOf::Game(e.game.id.0.clone()), source))
        });
        let projects = self.projects.iter().filter_map(|p| {
            p.project
                .cover
                .as_ref()
                .map(|source| (ArtOf::Project(p.project.id.clone()), source))
        });
        games
            .chain(projects)
            .filter_map(|(of, source)| match source {
                ImageSource::Url(url) => Some((of, url.clone())),
                ImageSource::File(_) => None,
            })
            .map(|(of, url)| {
                let path = dir.join(cache_file_name(&url));
                (of, url, path)
            })
            .filter(|(_, _, path)| !path.is_file())
            .collect()
    }

    /// Reloads one game's or project's images (its art just arrived in the
    /// cache).
    fn reload_art(&mut self, of: &ArtOf) {
        match of {
            ArtOf::Game(id) => {
                if let Some(index) = self.entries.iter().position(|e| &e.game.id.0 == id) {
                    let game = self.entries[index].game.clone();
                    self.entries[index] = entry(index, game);
                }
            }
            ArtOf::Project(id) => {
                if let Some(index) = self.projects.iter().position(|p| &p.project.id == id) {
                    let project = self.projects[index].project.clone();
                    self.projects[index] = project_entry(index, project);
                }
            }
        }
    }

    fn random(&mut self) -> usize {
        // xorshift64
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed as usize
    }

    fn reshuffle(&mut self) {
        let count = self.entries.len();
        if count == 0 {
            return;
        }
        self.featured = self.random() % count;
        let mut rest: Vec<usize> = (0..count).filter(|&i| i != self.featured).collect();
        for i in (1..rest.len()).rev() {
            let j = self.random() % (i + 1);
            rest.swap(i, j);
        }
        rest.truncate(PICKS);
        self.picks = rest;
    }

    /// The picks of the art direction's Home mockup, for side-by-side snapshots.
    pub fn design_picks(&mut self) {
        let find = |name: &str| self.entries.iter().position(|e| e.name == name);
        if let Some(featured) = find("Katana ZERO") {
            self.featured = featured;
        }
        self.picks = [
            "Inscryption",
            "Lethal Company",
            "Noita",
            "Freeways",
            "Portal 2",
        ]
        .iter()
        .filter_map(|name| find(name))
        .collect();
    }

    /// Features `name` on Home (headless scenes).
    pub fn feature(&mut self, name: &str) {
        if let Some(featured) = self.index_of(name) {
            self.featured = featured;
        }
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.name == name)
    }

    pub fn id_of(&self, index: usize) -> SharedString {
        self.entries[index].item.id.clone()
    }

    fn library(&self) -> Vec<GameItem> {
        let mut games: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| self.tag.as_ref().is_none_or(|tag| e.tags.contains(tag)))
            .collect();
        if self.descending {
            games.reverse();
        }
        games.iter().map(|e| e.item.clone()).collect()
    }

    /// Tags by count, then name, as in the design.
    fn tags(&self) -> Vec<String> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for tag in self.entries.iter().flat_map(|e| &e.tags) {
            *counts.entry(tag).or_default() += 1;
        }
        let mut tags: Vec<(&str, usize)> = counts.into_iter().collect();
        tags.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        tags.into_iter().map(|(t, _)| t.to_owned()).collect()
    }

    /// The tag chips: "All tags", the tags, then the more / less toggle.
    /// The library page wraps them into rows.
    fn chips(&self) -> Vec<Chip> {
        let tags = self.tags();
        let shown = if self.all_tags {
            tags.len()
        } else {
            TOP_TAGS.min(tags.len())
        };
        let mut chips = vec![Chip {
            label: "All tags".into(),
            selected: self.tag.is_none(),
            more: false,
        }];
        chips.extend(tags.iter().take(shown).map(|t| Chip {
            label: t.as_str().into(),
            selected: self.tag.as_ref() == Some(t),
            more: false,
        }));
        if tags.len() > TOP_TAGS {
            chips.push(Chip {
                label: if self.all_tags {
                    "Show less".into()
                } else {
                    format!("+{} more", tags.len() - shown).into()
                },
                selected: false,
                more: true,
            });
        }
        chips
    }

    fn apply(&self, ui: &AppWindow) {
        let store = ui.global::<Store>();
        let items = |v: Vec<GameItem>| ModelRc::new(VecModel::from(v));
        let query = self.search.to_lowercase();
        store.set_sidebar_games(items(
            self.entries
                .iter()
                .filter(|e| query.is_empty() || e.name.to_lowercase().contains(&query))
                .map(|e| e.item.clone())
                .collect(),
        ));
        store.set_game_count(self.entries.len() as i32);
        store.set_library_games(items(self.library()));
        store.set_sort_descending(self.descending);
        if let Some(featured) = self.entries.get(self.featured) {
            store.set_featured(featured.item.clone());
        }
        store.set_picks(items(
            self.picks
                .iter()
                .map(|&i| self.entries[i].item.clone())
                .collect(),
        ));
        store.set_favorites(items(
            self.entries
                .iter()
                .filter(|e| self.favorites.contains(e.item.id.as_str()))
                .map(|e| e.item.clone())
                .collect(),
        ));
        store.set_chips(ModelRc::new(VecModel::from(self.chips())));
        store.set_projects(ModelRc::new(VecModel::from(self.project_items())));
        store.set_library_dir(
            self.dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
                .into(),
        );
        if let Some(current) = self.current.and_then(|i| self.entries.get(i)) {
            store.set_detail(current.detail.clone());
            store.set_favorite(self.favorites.contains(current.item.id.as_str()));
            // Its screenshots, videos and description; a no-op when unchanged.
            gallery::open(
                ui,
                &current.game.id.0,
                &current.game.metadata,
                std::env::var_os("STDG_POC_NO_DOWNLOAD").is_none(),
            );
        } else {
            gallery::close(ui);
        }
    }

    /// The Projects page's cards; Play only for a game in the library.
    fn project_items(&self) -> Vec<ProjectItem> {
        self.projects
            .iter()
            .map(|p| {
                let playable = p
                    .project
                    .game
                    .as_ref()
                    .is_some_and(|id| self.entries.iter().any(|e| e.item.id == id.as_str()));
                ProjectItem {
                    playable,
                    ..p.item.clone()
                }
            })
            .collect()
    }

    /// Tells the runtime side which game the page shows.
    fn opened(&self) {
        if let Some(entry) = self.current.and_then(|i| self.entries.get(i)) {
            actions::game_opened(
                &entry.game.id.0,
                &entry.detail.install_id,
                entry.detail.remote,
                &entry.detail.location,
            );
        }
    }

    fn save_prefs(&self, ui: &AppWindow) {
        // The rest (the close button) is kept as it is.
        let mut prefs = prefs::load();
        prefs.theme = if ui.global::<Theme>().get_light() {
            "light".into()
        } else {
            "dark".into()
        };
        prefs.favorites.clone_from(&self.favorites);
        prefs::save(&prefs);
    }

    fn open(&mut self, ui: &AppWindow, id: &str) {
        let Some(index) = self.entries.iter().position(|e| e.item.id == id) else {
            return;
        };
        self.current = Some(index);
        let store = ui.global::<Store>();
        let modes = &self.entries[index].detail.modes;
        let mode = modes
            .iter()
            .find(|m| m.as_str() == "default")
            .or_else(|| modes.iter().next())
            .unwrap_or_default();
        store.set_mode(mode);
        store.set_copied(false);
        self.apply(ui);
        self.opened();
        let nav = ui.global::<Nav>();
        nav.set_page(3);
        nav.set_scroll_y(0.0);
    }
}

/// Loads the library and wires the store's callbacks.
pub fn install(ui: &AppWindow) -> Rc<RefCell<State>> {
    let state = Rc::new(RefCell::new(State::load()));
    ui.global::<Theme>()
        .set_light(prefs::load().theme == "light");
    actions::set_library_dirs(ui, &state.borrow().dirs);
    state.borrow().apply(ui);
    let store = ui.global::<Store>();

    // Each callback: mutate, then rebuild the models.
    let on = |f: fn(&mut State, &AppWindow)| {
        let state = state.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let mut state = state.borrow_mut();
                f(&mut state, &ui);
                state.apply(&ui);
            }
        }
    };
    store.on_reshuffle(on(|s, _| s.reshuffle()));
    store.on_toggle_favorite(on(|s, ui| {
        if let Some(i) = s.current {
            let id = s.entries[i].item.id.to_string();
            if !s.favorites.remove(&id) {
                s.favorites.insert(id);
            }
            s.save_prefs(ui);
        }
    }));
    // A theme switch: the new theme spreads from the control clicked.
    crate::reveal::install(ui, on(|s, ui| s.save_prefs(ui)));
    store.on_rescan(on(|s, ui| {
        s.rescan();
        if s.current.is_none() && ui.global::<Nav>().get_page() == 3 {
            // The open game's config is gone.
            ui.global::<Nav>().set_page(1);
        }
        s.opened();
    }));
    {
        let state = state.clone();
        store.on_open_folder(move || {
            if let Some(dir) = state.borrow().dirs.iter().find(|d| d.is_dir()) {
                spawn_open(dir);
            }
        });
    }
    store.on_open_url(|url| spawn_open(Path::new(url.as_str())));

    {
        let state = state.clone();
        let weak = ui.as_weak();
        store.on_open_game(move |id| {
            if let Some(ui) = weak.upgrade() {
                state.borrow_mut().open(&ui, &id);
            }
        });
    }
    {
        let state = state.clone();
        let weak = ui.as_weak();
        store.on_search(move |text| {
            if let Some(ui) = weak.upgrade() {
                let mut state = state.borrow_mut();
                state.search = text.to_string();
                state.apply(&ui);
            }
        });
    }
    {
        let state = state.clone();
        let weak = ui.as_weak();
        store.on_set_sort(move |descending| {
            if let Some(ui) = weak.upgrade() {
                let mut state = state.borrow_mut();
                state.descending = descending;
                state.apply(&ui);
            }
        });
    }
    {
        let state = state.clone();
        let weak = ui.as_weak();
        store.on_chip_clicked(move |chip| {
            if let Some(ui) = weak.upgrade() {
                let mut state = state.borrow_mut();
                if chip.more {
                    state.all_tags = !state.all_tags;
                } else if chip.label == "All tags" {
                    state.tag = None;
                } else {
                    state.tag = Some(chip.label.to_string());
                }
                state.apply(&ui);
            }
        });
    }
    {
        let state = state.clone();
        let weak = ui.as_weak();
        store.on_open_config(move || {
            if weak.upgrade().is_some()
                && let Some(i) = state.borrow().current
            {
                spawn_open(Path::new(state.borrow().entries[i].detail.config.as_str()));
            }
        });
    }
    {
        // Slint has no clipboard API outside its text fields: arboard.
        let weak = ui.as_weak();
        store.on_copy_location(move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(text) = actions::location() else {
                return;
            };
            // Only the path, without the "(storage ... unavailable)" note.
            let path = text.lines().next().unwrap_or_default().to_owned();
            if let Err(error) = clipboard::copy(&path) {
                eprintln!("copy location: {error}");
                return;
            }
            ui.global::<Store>().set_copied(true);
            let weak = weak.clone();
            Timer::single_shot(Duration::from_millis(1500), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Store>().set_copied(false);
                }
            });
        });
    }
    if state.borrow().server.is_some() {
        sync_configs(&state, ui);
    } else {
        download_missing_art(&state, ui);
    }
    state
}

/// Copies the server's configs into the cache on a worker thread (the
/// library shows the cached copies meanwhile), then reads the library again
/// and refreshes the metadata ([`refresh_metadata`]). `STDG_POC_NO_DOWNLOAD=1`
/// skips it.
fn sync_configs(state: &Rc<RefCell<State>>, ui: &AppWindow) {
    if std::env::var_os("STDG_POC_NO_DOWNLOAD").is_some() {
        return;
    }
    let Some(url) = state.borrow().server.as_ref().map(|s| s.url.clone()) else {
        return;
    };
    share(state, ui);
    std::thread::spawn(move || {
        match server::sync_configs(&url) {
            Ok(report) => eprintln!("configs from {url}: {report}"),
            Err(error) => eprintln!(
                "configs from {url}: {:#}; using the cached configs",
                anyhow::Error::from(error)
            ),
        }
        let _ = slint::invoke_from_event_loop(|| {
            let Some((state, weak)) = STATE.with(|s| s.borrow().clone()) else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            state.borrow_mut().rescan();
            state.borrow().apply(&ui);
            refresh_metadata(&state, &ui);
        });
    });
}

/// Asks the server for every game's metadata on a worker thread (the
/// library shows the cached copies meanwhile), then reads the library again
/// and downloads the art still missing. `STDG_POC_NO_DOWNLOAD=1` skips it.
fn refresh_metadata(state: &Rc<RefCell<State>>, ui: &AppWindow) {
    if std::env::var_os("STDG_POC_NO_DOWNLOAD").is_some() {
        return;
    }
    let (server, keys) = {
        let state = state.borrow();
        let Some(server) = state.server.clone() else {
            return;
        };
        let keys: Vec<_> = state
            .entries
            .iter()
            .filter_map(|e| e.game.metadata_key.map(|key| (e.game.id.0.clone(), key)))
            .collect();
        (server, keys)
    };
    share(state, ui);
    std::thread::spawn(move || {
        // One check first: a server that is down would make every request wait.
        if let Err(error) = server::ping(&server.url) {
            eprintln!("metadata server: {error:#}; using cached metadata");
        } else {
            for (id, key) in keys {
                match server.fetch(key) {
                    Ok(_) | Err(MetadataError::UnknownGame(_)) => {}
                    Err(error) => eprintln!("metadata for {id} ({key}): {error}"),
                }
            }
        }
        let _ = slint::invoke_from_event_loop(|| {
            let Some((state, weak)) = STATE.with(|s| s.borrow().clone()) else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            state.borrow_mut().rescan();
            state.borrow().apply(&ui);
            download_missing_art(&state, &ui);
        });
    });
}

/// Keeps the state and its window where worker threads' posts reach them.
fn share(state: &Rc<RefCell<State>>, ui: &AppWindow) {
    STATE.with(|s| *s.borrow_mut() = Some((state.clone(), ui.as_weak())));
}

/// Downloads the art missing from the image cache on a worker thread, and
/// shows each game's as soon as it is there. `STDG_POC_NO_DOWNLOAD=1` skips it.
fn download_missing_art(state: &Rc<RefCell<State>>, ui: &AppWindow) {
    if std::env::var_os("STDG_POC_NO_DOWNLOAD").is_some() {
        return;
    }
    let missing = state.borrow().missing_art();
    if missing.is_empty() {
        return;
    }
    // The state lives on the UI thread: reached again from there by a thread local.
    share(state, ui);
    std::thread::spawn(move || {
        for (of, url, path) in missing {
            if let Err(error) = images::download(&url, &path) {
                eprintln!("art for {of} ({url}): {error:#}");
                continue;
            }
            let _ = slint::invoke_from_event_loop(move || {
                STATE.with(|s| {
                    if let Some((state, weak)) = s.borrow().as_ref()
                        && let Some(ui) = weak.upgrade()
                    {
                        let mut state = state.borrow_mut();
                        state.reload_art(&of);
                        state.apply(&ui);
                    }
                });
            });
        }
    });
}

/// The state and its window, for what worker threads post back.
type Shared = (Rc<RefCell<State>>, slint::Weak<AppWindow>);

thread_local! {
    static STATE: RefCell<Option<Shared>> =
        const { RefCell::new(None) };
}

/// Re-applies the models (after changing the state from outside).
pub fn apply(state: &Rc<RefCell<State>>, ui: &AppWindow) {
    state.borrow().apply(ui);
}

fn spawn_open(path: &Path) {
    if let Err(error) = std::process::Command::new("xdg-open").arg(path).spawn() {
        eprintln!("xdg-open {}: {error}", path.display());
    }
}

fn entry(index: usize, game: library::GameEntry) -> Entry {
    let meta = &game.metadata;
    let images = &meta.images;
    let art = [&images.header, &images.hero, &images.cover]
        .into_iter()
        .flatten()
        .find_map(load_image);
    let hero = [&images.hero, &images.header]
        .into_iter()
        .flatten()
        .find_map(load_image);
    let logo = images.logo.as_ref().and_then(load_image);
    let tint = TINTS[index % TINTS.len()];
    let item = GameItem {
        id: game.id.0.as_str().into(),
        name: meta.name.as_str().into(),
        initials: initials(&meta.name).into(),
        tags: meta
            .tags
            .iter()
            .map(|t| t.to_uppercase())
            .collect::<Vec<_>>()
            .join(" · ")
            .into(),
        tint: Color::from_argb_encoded(0xFF00_0000 | tint),
        has_art: art.is_some(),
        art: art.unwrap_or_default(),
        has_hero: hero.is_some(),
        hero: hero.unwrap_or_default(),
        has_logo: logo.is_some(),
        logo: logo.unwrap_or_default(),
        video: meta
            .movies
            .first()
            .map(|movie| gallery::location(&movie.source))
            .unwrap_or_default()
            .into(),
    };
    let config = &game.config;
    let platform = match &config.target {
        Some(TargetKind::NativeLinux) => "Linux".to_owned(),
        Some(TargetKind::Windows) => "Windows".to_owned(),
        Some(TargetKind::Rom(platform)) => platform.0.to_uppercase(),
        None => "Unknown".to_owned(),
    };
    let modes: Vec<SharedString> = game
        .enabled_modes()
        .into_iter()
        .map(|m| m.0.as_str().into())
        .collect();
    let detail = GameDetail {
        item: item.clone(),
        description: meta
            .short_description
            .clone()
            .or_else(|| meta.description.clone())
            .unwrap_or_default()
            .into(),
        raw_tags: ModelRc::new(VecModel::from(
            meta.tags
                .iter()
                .map(|t| SharedString::from(t.to_uppercase()))
                .collect::<Vec<_>>(),
        )),
        platform: platform.into(),
        app_id: config.app_id.clone().unwrap_or_default().into(),
        location: config
            .root
            .as_ref()
            .map(|r| r.display().to_string())
            .unwrap_or_default()
            .into(),
        config: game.config_path.display().to_string().into(),
        modes: ModelRc::new(VecModel::from(modes)),
        install_id: config
            .install
            .as_ref()
            .map(|i| i.game.as_str())
            .unwrap_or_default()
            .into(),
        remote: stdg_launcher::plan::can_play_remotely(config),
    };
    debug_assert!(detail.modes.row_count() < 100);
    Entry {
        name: meta.name.clone(),
        tags: meta.tags.clone(),
        item,
        detail,
        game,
    }
}

fn project_entry(index: usize, project: Project) -> ProjectEntry {
    let art = project.cover.as_ref().and_then(load_image);
    let tint = TINTS[index % TINTS.len()];
    let byline = project
        .campus
        .iter()
        .cloned()
        .chain(project.year.map(|y| y.to_string()))
        .collect::<Vec<_>>()
        .join(" · ");
    let item = ProjectItem {
        id: project.id.as_str().into(),
        name: project.name.as_str().into(),
        initials: initials(&project.name).into(),
        authors: project.authors.join(" · ").into(),
        byline: byline.into(),
        description: project.description.clone().unwrap_or_default().into(),
        tags: project
            .tags
            .iter()
            .map(|t| t.to_uppercase())
            .collect::<Vec<_>>()
            .join(" · ")
            .into(),
        tint: Color::from_argb_encoded(0xFF00_0000 | tint),
        has_art: art.is_some(),
        art: art.unwrap_or_default(),
        repo: project.repo.clone().unwrap_or_default().into(),
        game_id: project.game.clone().unwrap_or_default().into(),
        // Set against the library in `State::project_items`.
        playable: false,
    };
    ProjectEntry { project, item }
}

/// "Counter-Strike 2" → "C2", "Balatro" → "BA", "R.E.P.O." → "RE".
fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(' ')
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .collect();
    let first = |w: &str| w.chars().find(|c| c.is_alphanumeric());
    let letters: String = if words.len() >= 2 {
        first(words[0]).into_iter().chain(first(words[1])).collect()
    } else {
        name.chars()
            .filter(|c| c.is_alphanumeric())
            .take(2)
            .collect()
    };
    letters.to_uppercase()
}

/// A local file, or a URL already in the `stdg-gui` image cache.
fn load_image(source: &ImageSource) -> Option<Image> {
    let path = match source {
        ImageSource::File(path) => path.clone(),
        ImageSource::Url(url) => cache_dir()?.join(cache_file_name(url)),
    };
    // Checked first: Slint logs every image it fails to load.
    path.is_file()
        .then(|| Image::load_from_path(&path).ok())
        .flatten()
}

pub fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache")))
        .map(|cache| cache.join("stdgames/images"))
}

/// Same naming as `stdg-gui/src/images.rs`: FNV-1a 64 of the URL + extension.
pub fn cache_file_name(url: &str) -> String {
    let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    let extension = url
        .rsplit('/')
        .next()
        .and_then(|last| last.split(['?', '#']).next())
        .and_then(|last| last.rsplit_once('.'))
        .map(|(_, ext)| ext)
        .filter(|ext| {
            (1..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap_or("img");
    format!("{hash:016x}.{}", extension.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::{PICKS, State, initials};

    /// On the first launch, the configs arrive after the first scan.
    #[test]
    fn home_is_drawn_again_once_games_arrive_then_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut state = State {
            seed: 42,
            dirs: vec![dir.path().to_path_buf()],
            ..State::default()
        };
        state.rescan();
        assert!(state.entries.is_empty());
        let add = |name: &str| {
            std::fs::write(
                dir.path().join(format!("{name}.toml")),
                "target = { kind = \"windows\" }\nroot = \"/none\"\n\
                 executable = \"a.exe\"\n[modes.steam]\nenabled = true\n",
            )
            .expect("write");
        };
        for i in 0..20 {
            add(&format!("game{i:02}"));
        }
        state.rescan();
        assert_eq!(state.entries.len(), 20);
        assert_eq!(state.picks.len(), PICKS);
        assert!(!state.picks.contains(&state.featured));
        assert_ne!(state.featured, 0, "drawn, not the first (seeded)");

        // A later scan moves the indices, not the games shown.
        let shown = |s: &State| {
            [s.featured]
                .iter()
                .chain(&s.picks)
                .map(|&i| s.entries[i].item.id.clone())
                .collect::<Vec<_>>()
        };
        let before = shown(&state);
        add("a-new-one");
        state.rescan();
        assert_eq!(shown(&state), before);
    }

    #[test]
    fn initials_follow_the_design() {
        for (name, expected) in [
            ("Balatro", "BA"),
            ("Counter-Strike 2", "C2"),
            ("Deep Rock Galactic", "DR"),
            ("Hollow Knight: Silksong", "HK"),
            ("R.E.P.O.", "RE"),
            ("Slay the Spire 2", "ST"),
            ("The Binding of Isaac: Rebirth", "TB"),
            ("V Rising", "VR"),
            ("Mario Kart 8 Deluxe", "MK"),
        ] {
            assert_eq!(initials(name), expected, "{name}");
        }
    }
}

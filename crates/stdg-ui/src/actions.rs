//! The runtime actions behind the UI (`Rt` global): launch and stop, Steam,
//! save profiles, installs, downloads, clients, storages.
//!
//! Launches run `stdgames run` as a subprocess ([`crate::runtime`]), as do
//! clients that need a terminal. Everything else calls the
//! [`Runtime`] (the `stdg-launcher` API, or the headless scenarios' fake) on a
//! worker thread, under `catch_unwind`: a panic there ends the action with an
//! error, not the launcher. Results and events come back to the UI thread
//! with `slint::invoke_from_event_loop` and land in [`Actions`], kept in a
//! thread local of the UI thread.

use std::{
    any::Any,
    cell::RefCell,
    collections::BTreeSet,
    panic::AssertUnwindSafe,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use slint::{ComponentHandle as _, ModelRc, SharedString, VecModel, Weak};
use stdg_launcher::{
    clients::{ClientEvent, ClientState, Ready, StopOutcome},
    downloads::{InstallEvent, InstallOutcome, InstallProgress, InstallReport, InstalledGame},
    downloads::{LocalState, ServerGame},
    is_cancelled,
    steam::{Direction, Guard, LoggedIn, Logout, SyncStep},
    storage::{StorageReport, human},
};
use zeroize::Zeroizing;

use crate::{
    AppWindow, ClientRow, DownloadRow, LogLine, Profile, Rt, StorageRow, Store,
    backend::{self, Login, LoginFailure, Runtime},
    launch_progress::{Activity, Seen},
    runtime::{self, Event, Job, Stream},
    tray,
};

/// Kept lines per log.
const LOG_LINES: usize = 400;

thread_local! {
    static ACTIONS: RefCell<Option<Actions>> = const { RefCell::new(None) };
}

/// Which subprocess an event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Run,
    /// Starting a client that needs a terminal.
    Client,
}

/// Which log the log viewer shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Run,
    Task,
}

/// What to read again once a task ended well.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    Nothing,
    Profiles,
    Downloads,
}

#[derive(Default)]
struct Log {
    lines: Vec<LogLine>,
    /// The last line is a progress line, replaced by the next one.
    live: bool,
}

/// Whether a line reads as an error: stderr, except `tracing`'s
/// `INFO`/`WARN`/`DEBUG`/`TRACE` lines (the CLI logs at `INFO` to stderr).
fn is_error(stream: Stream, text: &str) -> bool {
    let level = text.trim_start();
    stream == Stream::Err
        && !["INFO", "WARN", "DEBUG", "TRACE"]
            .iter()
            .any(|l| level.starts_with(l))
}

impl Log {
    fn push(&mut self, text: &str, err: bool) {
        if self.lines.len() >= LOG_LINES {
            self.lines.remove(0);
        }
        self.lines.push(LogLine {
            text: text.into(),
            err,
        });
        self.live = false;
    }

    /// A progress line: it replaces the previous one, as `\r` does in a terminal.
    fn progress(&mut self, text: &str) {
        if self.live {
            self.lines.pop();
        }
        self.push(text, false);
        self.live = true;
    }

    /// The last error line, without `tracing`'s `ERROR stdgames:` prefix.
    fn last_error(&self) -> Option<String> {
        let lines = || self.lines.iter().rev();
        lines()
            .find(|l| l.text.trim_start().starts_with("ERROR"))
            .or_else(|| lines().find(|l| l.err))
            .map(|l| {
                let text = l.text.trim();
                text.split_once("stdgames: ")
                    .map_or(text, |(_, rest)| rest)
                    .to_owned()
            })
    }
}

/// The open game, as the runtime sees it.
#[derive(Default, Clone)]
struct Game {
    id: String,
    install_id: String,
    /// Can be played from the remote storage.
    remote: bool,
    raw_location: String,
}

/// The action on the open game in progress (cloud, install, saves, logout).
struct Task {
    id: u64,
    /// `install`, `update`, `uninstall`, `steam` or `saves`.
    kind: String,
    then: Then,
    /// Set to stop it; `None` when it cannot be stopped (anymore).
    cancel: Option<Arc<AtomicBool>>,
}

/// A Steam login in progress.
struct LoginRun {
    id: u64,
    /// Ends the wait for the confirmation (closing the dialog).
    cancel: Arc<AtomicBool>,
    /// Once Steam took the password.
    flow: Option<Arc<dyn Login>>,
    /// A worker waits for the confirmation.
    waiting: bool,
}

struct Actions {
    ui: Weak<AppWindow>,
    runtime: Arc<dyn Runtime>,
    run: Option<Job>,
    stopping: bool,
    run_log: Log,
    /// What the launch downloads or sets up before the game (Conty's NVIDIA driver).
    activity: Activity,
    /// Quit asked while a game runs: the launcher ends with the game.
    quitting: bool,
    login: Option<LoginRun>,
    task: Option<Task>,
    task_log: Log,
    /// Set to stop fetching the default packages, while that runs.
    preload: Option<Arc<AtomicBool>>,
    /// A client starts or stops.
    client_busy: bool,
    /// `stdgames client start`, for a client that needs a terminal.
    client_job: Option<Job>,
    /// Clients that need a terminal: started through `stdgames client start`.
    interactive: BTreeSet<String>,
    shown_log: Option<Shown>,
    storages: StorageReport,
    installed: Vec<InstalledGame>,
    game: Game,
    /// The last id given to a task or a login.
    ids: u64,
}

fn with(f: impl FnOnce(&mut Actions, &AppWindow)) {
    ACTIONS.with(|actions| {
        let mut actions = actions.borrow_mut();
        let Some(actions) = actions.as_mut() else {
            return;
        };
        if let Some(ui) = actions.ui.upgrade() {
            f(actions, &ui);
        }
    });
}

/// Runs `f` on the UI thread, from any thread.
fn on_ui(f: impl FnOnce(&mut Actions, &AppWindow) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with(f));
}

/// Posts subprocess events of `kind` to the UI thread.
fn post(kind: Kind) -> impl Fn(Event) + Send + Sync + 'static {
    move |event| on_ui(move |actions, ui| actions.event(ui, kind, event))
}

/// What a panic says.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into());
    format!("the runtime crashed: {text}")
}

/// Runs `work` with `runtime` on a worker thread, then `done` with its result
/// on the UI thread; a panic in `work` comes back as `Err` with its message.
fn background<T: Send + 'static>(
    runtime: &Arc<dyn Runtime>,
    work: impl FnOnce(&dyn Runtime) -> T + Send + 'static,
    done: impl FnOnce(&mut Actions, &AppWindow, Result<T, String>) + Send + 'static,
) {
    let runtime = runtime.clone();
    thread::spawn(move || {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| work(&*runtime)))
            .map_err(|payload| panic_message(&*payload));
        on_ui(move |actions, ui| done(actions, ui, result));
    });
}

/// A worker's result and its errors (with their causes) as one.
fn flat<T>(result: Result<anyhow::Result<T>, String>) -> Result<T, String> {
    result.and_then(|r| r.map_err(|e| format!("{e:#}")))
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

/// Wires the `Rt` callbacks and reads the runtime's state once, through
/// [`backend::current`].
pub fn install(ui: &AppWindow) {
    ACTIONS.with(|actions| {
        *actions.borrow_mut() = Some(Actions {
            ui: ui.as_weak(),
            runtime: backend::current(),
            run: None,
            stopping: false,
            run_log: Log::default(),
            activity: Activity::default(),
            quitting: false,
            login: None,
            task: None,
            task_log: Log::default(),
            preload: None,
            client_busy: false,
            client_job: None,
            interactive: BTreeSet::new(),
            shown_log: None,
            storages: StorageReport::default(),
            installed: Vec::new(),
            game: Game::default(),
            ids: 0,
        });
    });
    let rt = ui.global::<Rt>();
    rt.set_binary(runtime::binary().display().to_string().into());
    rt.set_binary_found(runtime::binary_found());

    rt.on_play(|| with(|a, ui| a.play(ui, false)));
    rt.on_play_remote(|| with(|a, ui| a.play(ui, true)));
    rt.on_stop(|| with(Actions::stop));
    rt.on_show_log(|which| {
        with(|a, ui| {
            a.shown_log = Some(if which == "run" {
                Shown::Run
            } else {
                Shown::Task
            });
            ui.global::<Rt>().set_log_open(true);
            a.refresh_log(ui);
        });
    });
    rt.on_copy_log(|| {
        with(|_, ui| {
            let rt = ui.global::<Rt>();
            if let Err(error) = crate::clipboard::copy(&rt.get_log_text()) {
                eprintln!("copy log: {error}");
                return;
            }
            rt.set_log_copied(true);
            let weak = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<Rt>().set_log_copied(false);
                }
            });
        });
    });
    rt.on_login(|account, password| {
        // Our copy is wiped once Steam has it; Slint's own cannot be.
        let password = Zeroizing::new(password.to_string());
        with(|a, ui| a.login(ui, account.trim(), password));
    });
    rt.on_guard(|code| with(|a, ui| a.guard(ui, code.trim())));
    rt.on_close_login(|| {
        with(|a, ui| {
            if let Some(login) = a.login.take() {
                login.cancel.store(true, Ordering::Relaxed);
            }
            let rt = ui.global::<Rt>();
            rt.set_login_open(false);
            rt.set_login_phase("form".into());
            rt.set_login_message(SharedString::new());
        });
    });
    rt.on_logout(|| {
        with(|a, ui| {
            a.task(
                ui,
                ("steam", "Logging out of Steam"),
                "steam::logout()",
                Then::Nothing,
                false,
                |runtime, _, _| {
                    Ok(vec![match runtime.logout()? {
                        Logout::Removed(path) => format!("removed {}", path.display()),
                        Logout::NotLoggedIn => "not logged in".into(),
                    }])
                },
            );
        });
    });
    rt.on_cloud(|direction| {
        with(|a, ui| {
            let (label, direction) = if direction == "pull" {
                ("Pulling Steam Cloud saves", Direction::Pull)
            } else {
                ("Pushing saves to Steam Cloud", Direction::Push)
            };
            let store = ui.global::<Store>();
            let game = store.get_detail().item.id.to_string();
            let mode = store.get_mode().to_string();
            let profile =
                Some(ui.global::<Rt>().get_profile().to_string()).filter(|p| !p.is_empty());
            let header = format!("steam::sync({game:?}, {mode:?}, {profile:?}, {direction:?})");
            a.task(
                ui,
                ("steam", label),
                &header,
                Then::Profiles,
                true,
                move |runtime, report, cancel| {
                    let synced = runtime.sync(
                        &game,
                        &mode,
                        profile,
                        direction,
                        &|step| report.sync_step(step),
                        cancel,
                    )?;
                    let mut lines = vec![format!(
                        "{} ({}): {}",
                        synced.game, synced.profile, synced.report
                    )];
                    lines.extend(
                        synced
                            .report
                            .unmapped
                            .iter()
                            .map(|name| format!("  not in a save dir of this launch: {name}")),
                    );
                    Ok(lines)
                },
            );
        });
    });
    rt.on_refresh_settings(|| with(|a, _| a.refresh_settings()));
    rt.on_check_server(|| {
        with(|a, ui| {
            ui.global::<Rt>()
                .set_downloads_message("Asking the game server…".into());
            background(
                &a.runtime,
                |runtime| runtime.server_games(),
                |_, ui, result| {
                    let rt = ui.global::<Rt>();
                    match flat(result) {
                        Ok(games) => {
                            rt.set_downloads_message(
                                format!("{} games on the game server", games.len()).into(),
                            );
                            rt.set_server_games(model(games.iter().map(server_row).collect()));
                        }
                        Err(error) => rt.set_downloads_message(error.into()),
                    }
                },
            );
        });
    });
    rt.on_install(|| with(|a, ui| a.download(ui, "install")));
    rt.on_update(|| with(|a, ui| a.download(ui, "update")));
    rt.on_uninstall(|| with(|a, ui| a.download(ui, "uninstall")));
    rt.on_cancel_task(|| {
        with(|a, _| {
            // Installs and updates resume where they stopped; a Steam Cloud
            // sync until it exchanges files. The other actions are short.
            if let Some(cancel) = a.task.as_ref().and_then(|t| t.cancel.as_ref()) {
                cancel.store(true, Ordering::Relaxed);
            }
        });
    });
    rt.on_open_install_folder(|| {
        with(|_, ui| {
            let dir = ui.global::<Rt>().get_install_dir().to_string();
            if !dir.is_empty() {
                let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
            }
        });
    });
    rt.on_client_start(|id| with(|a, ui| a.client(ui, true, &id)));
    rt.on_client_stop(|id| with(|a, ui| a.client(ui, false, &id)));
    rt.on_new_profile(|name, copy| {
        with(|a, ui| {
            let name = name.trim().to_owned();
            if name.is_empty() {
                ui.global::<Rt>()
                    .set_profiles_message("Give the new profile a name.".into());
                return;
            }
            let game = ui.global::<Store>().get_detail().item.id.to_string();
            let from = Some(ui.global::<Rt>().get_profile().to_string())
                .filter(|from| copy && !from.is_empty());
            a.task(
                ui,
                ("saves", &format!("Creating profile {name}")),
                &format!("saves::create({game:?}, {name:?}, {from:?})"),
                Then::Profiles,
                false,
                move |runtime, _, _| {
                    runtime.create_profile(&game, &name, from.as_deref())?;
                    Ok(vec![match from {
                        Some(from) => format!("profile {name} created from {from}"),
                        None => format!("profile {name} created"),
                    }])
                },
            );
        });
    });
    rt.on_use_profile(|name| {
        with(|a, ui| {
            let game = ui.global::<Store>().get_detail().item.id.to_string();
            // PLAY uses it from now on, as the runtime will.
            ui.global::<Rt>().set_profile(name.clone());
            let name = name.to_string();
            a.task(
                ui,
                ("saves", &format!("Using profile {name}")),
                &format!("saves::set_current({game:?}, {name:?})"),
                Then::Profiles,
                false,
                move |runtime, _, _| {
                    runtime.set_current_profile(&game, &name)?;
                    Ok(vec![format!("launches of {game} use profile {name}")])
                },
            );
        });
    });

    with(|a, _| {
        a.refresh_steam();
        a.refresh_storages();
        a.refresh_installed();
        a.start_preload();
    });
}

/// The game page now shows `id`: its location, install state, profiles.
/// Stops the running game (the tray's "Stop"): SIGTERM, SIGKILL when asked again.
pub fn stop_game() {
    with(Actions::stop);
}

/// Quits the launcher (the tray's "Quit"), stopping the game first if one runs.
pub fn quit() {
    let mut handled = false;
    with(|a, ui| {
        handled = true;
        a.quit(ui);
    });
    if !handled {
        let _ = slint::quit_event_loop();
    }
}

pub fn game_opened(id: &str, install_id: &str, remote: bool, raw_location: &str) {
    with(|a, ui| {
        let same = a.game.id == id;
        a.game = Game {
            id: id.to_owned(),
            install_id: install_id.to_owned(),
            remote,
            raw_location: raw_location.to_owned(),
        };
        a.show_location(ui);
        a.show_install(ui);
        if !same {
            ui.global::<Rt>().set_profile(SharedString::new());
            let rt = ui.global::<Rt>();
            // An install's end stays in the toast until seen or closed.
            let in_toast = matches!(rt.get_task_kind().as_str(), "install" | "update")
                && !rt.get_task_toast_closed();
            if a.task.is_none() && !in_toast {
                rt.set_task_state(SharedString::new());
                rt.set_task_label(SharedString::new());
            }
        }
        a.refresh_profiles(ui);
    });
}

/// The resolved location of the open game, for "copy location".
pub fn location() -> Option<String> {
    let mut out = None;
    with(|a, _| out = Some(a.storages.expand(&a.game.raw_location).0));
    out
}

/// A client's name: its id, as the project spells it.
fn client_name(id: &str) -> String {
    match id {
        "mgba" => return "mGBA".to_owned(),
        "retroarch" => return "RetroArch".to_owned(),
        _ => {}
    }
    let mut chars = id.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The library dirs shown in Settings.
pub fn set_library_dirs(ui: &AppWindow, dirs: &[PathBuf]) {
    let text = dirs
        .iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    ui.global::<Rt>().set_library_dirs(text.into());
}

fn installed_row(game: &InstalledGame) -> DownloadRow {
    DownloadRow {
        game: game.game.as_str().into(),
        version: game.version.as_str().into(),
        size: human(game.size).into(),
        note: game.dir.display().to_string().into(),
    }
}

fn server_row(game: &ServerGame) -> DownloadRow {
    DownloadRow {
        game: game.game.as_str().into(),
        version: game.version.as_str().into(),
        size: human(game.size).into(),
        note: match game.local {
            LocalState::Installed => "installed",
            LocalState::UpdateAvailable => "update available",
            LocalState::Absent => "",
        }
        .into(),
    }
}

/// `balatro: 1.2 GB / 3.6 GB (42.0 MB/s)`, as the CLI prints it.
fn progress_line(p: &InstallProgress) -> String {
    format!(
        "{}: {} / {} ({}/s)",
        p.game,
        human(p.done),
        human(p.total),
        human(p.rate())
    )
}

fn finished_line(report: &InstallReport) -> String {
    match &report.outcome {
        InstallOutcome::Installed { version } => format!(
            "{}: {version} installed in {}s ({} from the game server, {} from the LAN, {} reused)",
            report.game,
            report.elapsed.as_secs(),
            human(report.from_server()),
            human(report.from_lan),
            human(report.reused)
        ),
        InstallOutcome::UpToDate => format!("{}: up to date", report.game),
    }
}

/// A client event, as the CLI prints it.
fn client_line(event: ClientEvent) -> String {
    match event {
        ClientEvent::SettingUp { id, creates } => format!("client {id}: setting up {creates}"),
        ClientEvent::Starting { id, log } => {
            format!("client {id}: starting (log: {})", log.display())
        }
        ClientEvent::Waiting { id, timeout } => format!(
            "client {id}: waiting until ready (up to {}s; log in if it asks)",
            timeout.as_secs()
        ),
        ClientEvent::Killing { id } => format!("client {id}: still running, killing it"),
        ClientEvent::Stopped { id, outcome } => stopped_line(&id, outcome),
        ClientEvent::StopFailed { id, error } => format!("stopping {id}: {error}"),
    }
}

fn stopped_line(id: &str, outcome: StopOutcome) -> String {
    match outcome {
        StopOutcome::External => format!("client {id}: started outside stdgames, left running"),
        StopOutcome::NotRunning => format!("client {id}: not running"),
        StopOutcome::Stopped => format!("client {id}: stopped"),
    }
}

/// Reports a task's progress from its worker; dropped once the task ended.
#[derive(Debug, Clone, Copy)]
struct Reporter(u64);

impl Reporter {
    fn apply(self, f: impl FnOnce(&mut Actions, &AppWindow) + Send + 'static) {
        on_ui(move |a, ui| {
            if a.task.as_ref().is_some_and(|t| t.id == self.0) {
                f(a, ui);
                a.refresh_log(ui);
                a.publish_tray(ui);
            }
        });
    }

    fn line(self, text: String) {
        self.apply(move |a, _| a.task_log.push(&text, false));
    }

    fn install_event(self, event: InstallEvent) {
        match event {
            InstallEvent::Started { game } => self.line(format!("{game}: install started")),
            InstallEvent::LanUnavailable(error) => {
                self.line(format!("WARN LAN sharing off: {error}"));
            }
            InstallEvent::Progress(p) => self.apply(move |a, ui| {
                let rt = ui.global::<Rt>();
                if let Some(fraction) = p.fraction() {
                    rt.set_task_progress(fraction as f32);
                    rt.set_task_amounts(format!("{} of {}", human(p.done), human(p.total)).into());
                }
                a.task_log.progress(&progress_line(&p));
            }),
            InstallEvent::Finished(report) => self.line(finished_line(&report)),
        }
    }

    fn sync_step(self, step: SyncStep) {
        match step {
            SyncStep::Planning => self.line("finding the save dirs a launch binds".into()),
            SyncStep::Exchanging => self.apply(|a, _| {
                if let Some(task) = &mut a.task {
                    task.cancel = None;
                }
                a.task_log.push(
                    "exchanging files with Steam Cloud (no cancel from here)",
                    false,
                );
            }),
        }
    }
}

impl Actions {
    /// Launches the open game: from its install, or with `remote` from the
    /// remote storage (`stdgames run --remote`).
    fn play(&mut self, ui: &AppWindow, remote: bool) {
        if self.run.is_some() {
            return;
        }
        let store = ui.global::<Store>();
        let id = store.get_detail().item.id.to_string();
        let mode = store.get_mode().to_string();
        if id.is_empty() || mode.is_empty() {
            return;
        }
        let mut args = vec![
            "run".to_owned(),
            "--game".into(),
            id.clone(),
            "--mode".into(),
            mode,
        ];
        let profile = ui.global::<Rt>().get_profile().to_string();
        if !profile.is_empty() {
            args.extend(["--profile".into(), profile]);
        }
        if remote {
            args.push("--remote".into());
        }
        self.run_log = Log::default();
        self.run_log
            .push(&format!("$ stdgames {}", args.join(" ")), false);
        self.stopping = false;
        self.activity = Activity::default();
        let rt = ui.global::<Rt>();
        rt.set_run_game(id.as_str().into());
        rt.set_run_name(store.get_detail().item.name);
        rt.set_run_toast_closed(false);
        if self.task.is_none() {
            // An old action's error would hide this launch's.
            rt.set_task_state(SharedString::new());
        }
        rt.set_run_state("launching".into());
        rt.set_run_message(SharedString::new());
        store.set_running(true);
        store.set_running_id(id.into());
        self.pause_preload();
        self.run = runtime::spawn(&args, post(Kind::Run));
        self.show_activity(ui);
        self.refresh_log(ui);
    }

    /// Fetches the default packages (Proton) while nothing else goes on.
    fn start_preload(&mut self) {
        if self.preload.is_some() || self.run.is_some() || self.task.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.preload = Some(cancel.clone());
        background(
            &self.runtime,
            move |runtime| runtime.preload(&cancel),
            |a, _, result| {
                let paused = a.preload.take().is_some_and(|c| c.load(Ordering::Relaxed));
                match flat(result) {
                    Ok(0) => {}
                    Ok(_) => a.refresh_installed(),
                    // Idle again before it had stopped: go on.
                    Err(_) if paused => a.start_preload(),
                    // The launch that needs them says what is wrong.
                    Err(error) => eprintln!("preloading packages: {error}"),
                }
            },
        );
    }

    /// Leaves the network and the packages to a launch or an install; what
    /// was fetched is kept.
    fn pause_preload(&self) {
        if let Some(cancel) = &self.preload {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Shows the launch's download or setup step (the notice, the toast, the tray).
    fn show_activity(&self, ui: &AppWindow) {
        let rt = ui.global::<Rt>();
        rt.set_run_activity(self.activity.label.as_str().into());
        rt.set_run_progress(self.activity.progress.unwrap_or(-1.0));
        self.publish_tray(ui);
    }

    /// Tells the tray what runs and what downloads.
    fn publish_tray(&self, ui: &AppWindow) {
        let rt = ui.global::<Rt>();
        let task = self
            .task
            .as_ref()
            .filter(|t| matches!(t.kind.as_str(), "install" | "update"))
            .map(|_| {
                let progress = rt.get_task_progress();
                (
                    format!(
                        "{} {}",
                        rt.get_task_label().trim_end_matches('…'),
                        rt.get_task_game()
                    ),
                    (progress >= 0.0).then_some(progress),
                )
            });
        tray::set_status(tray::Status {
            game: self.run.as_ref().map(|_| rt.get_run_game().to_string()),
            activity: self
                .activity
                .active()
                .then(|| (self.activity.label.clone(), self.activity.progress)),
            task,
        });
    }

    /// Quit from the tray: now when no game runs, else once the game, asked
    /// to stop, has ended (saving its files); killed if it hangs.
    fn quit(&mut self, ui: &AppWindow) {
        if self.run.is_none() {
            let _ = slint::quit_event_loop();
            return;
        }
        if self.quitting {
            // Asked again: do not wait.
            self.stop(ui);
            return;
        }
        self.quitting = true;
        if !self.stopping {
            self.stop(ui);
        }
        slint::Timer::single_shot(std::time::Duration::from_secs(20), || {
            with(|a, ui| {
                if a.quitting && a.run.is_some() {
                    a.stop(ui);
                }
            });
        });
    }

    fn stop(&mut self, ui: &AppWindow) {
        let Some(job) = &self.run else { return };
        if self.stopping {
            // A second click: the game did not end on SIGTERM.
            job.kill();
            self.run_log.push("killed (SIGKILL)", true);
        } else {
            job.terminate();
            self.stopping = true;
            ui.global::<Rt>().set_run_state("stopping".into());
            self.run_log.push("stop asked (SIGTERM)", false);
        }
        self.refresh_log(ui);
    }

    /// Whether login `id` is still the one in progress (not closed, not ended).
    fn login_is(&self, id: u64) -> bool {
        self.login.as_ref().is_some_and(|l| l.id == id)
    }

    fn next_id(&mut self) -> u64 {
        self.ids += 1;
        self.ids
    }

    fn login(&mut self, ui: &AppWindow, account: &str, password: Zeroizing<String>) {
        let rt = ui.global::<Rt>();
        if account.is_empty() || password.is_empty() {
            rt.set_login_phase("error".into());
            rt.set_login_message("Enter the account name and the password.".into());
            return;
        }
        if self.login.is_some() {
            return;
        }
        rt.set_login_phase("working".into());
        rt.set_login_message("Connecting to Steam…".into());
        let id = self.next_id();
        self.login = Some(LoginRun {
            id,
            cancel: Arc::default(),
            flow: None,
            waiting: false,
        });
        self.task_log = Log::default();
        self.task_log
            .push(&format!("steam::begin_login({account:?}, ••••••)"), false);
        self.refresh_log(ui);
        let account = account.to_owned();
        background(
            &self.runtime,
            // The password is wiped when the closure drops it, right after.
            move |runtime| runtime.begin_login(&account, &password),
            move |a, ui, result| {
                a.login_begun(
                    ui,
                    id,
                    result.unwrap_or_else(|p| Err(LoginFailure::Other(p))),
                );
            },
        );
    }

    fn login_begun(
        &mut self,
        ui: &AppWindow,
        id: u64,
        result: Result<Arc<dyn Login>, LoginFailure>,
    ) {
        if !self.login_is(id) {
            // Closed meanwhile: the flow is dropped.
            return;
        }
        let flow = match result {
            Ok(flow) => flow,
            Err(failure) => {
                self.login_failed(ui, &failure);
                return;
            }
        };
        let guard = flow.guard();
        if let Some(login) = &mut self.login {
            login.flow = Some(flow);
        }
        let rt = ui.global::<Rt>();
        let wait_now = match guard {
            Guard::DeviceCode { or_approve } => {
                rt.set_login_phase("guard".into());
                rt.set_login_message(
                    if or_approve {
                        "Steam Guard code from the mobile app (or approve the login on the phone)"
                    } else {
                        "Steam Guard code from the mobile app"
                    }
                    .into(),
                );
                or_approve
            }
            Guard::EmailCode => {
                rt.set_login_phase("guard".into());
                rt.set_login_message("Steam Guard code from your email".into());
                false
            }
            Guard::Approve => {
                rt.set_login_phase("approve".into());
                rt.set_login_message("Approve the login on your phone or in the email.".into());
                true
            }
            Guard::None => true,
        };
        self.task_log
            .push(&format!("Steam Guard: {guard:?}"), false);
        if wait_now {
            self.login_wait();
        }
        self.refresh_log(ui);
    }

    /// Waits on a worker for the login's confirmation, once.
    fn login_wait(&mut self) {
        let Some(login) = self.login.as_mut().filter(|l| !l.waiting) else {
            return;
        };
        let Some(flow) = login.flow.clone() else {
            return;
        };
        login.waiting = true;
        let (id, cancel) = (login.id, login.cancel.clone());
        background(
            &self.runtime,
            move |_| flow.wait(&cancel),
            move |a, ui, result| {
                a.login_waited(
                    ui,
                    id,
                    result.unwrap_or_else(|p| Err(LoginFailure::Other(p))),
                );
            },
        );
    }

    fn login_waited(&mut self, ui: &AppWindow, id: u64, result: Result<LoggedIn, LoginFailure>) {
        if !self.login_is(id) {
            return;
        }
        match result {
            Ok(logged_in) => {
                self.login = None;
                self.task_log.push(
                    &format!(
                        "logged in as {}; login kept in {}",
                        logged_in.account,
                        logged_in.path.display()
                    ),
                    false,
                );
                let rt = ui.global::<Rt>();
                rt.set_login_open(false);
                rt.set_login_phase("form".into());
                rt.set_login_message(SharedString::new());
                self.refresh_steam();
            }
            Err(failure) => self.login_failed(ui, &failure),
        }
        self.refresh_log(ui);
    }

    /// Ends the login on `failure`; the form asks again.
    fn login_failed(&mut self, ui: &AppWindow, failure: &LoginFailure) {
        if let Some(login) = self.login.take() {
            login.cancel.store(true, Ordering::Relaxed);
        }
        self.task_log
            .push(&format!("ERROR {}", failure.detail()), true);
        let rt = ui.global::<Rt>();
        rt.set_login_phase("error".into());
        rt.set_login_message(failure.message().into());
        self.refresh_log(ui);
    }

    fn guard(&mut self, ui: &AppWindow, code: &str) {
        let Some(login) = &self.login else { return };
        let Some(flow) = login.flow.clone() else {
            return;
        };
        let rt = ui.global::<Rt>();
        if code.is_empty() {
            if login.waiting {
                // "or approve on the phone": the wait already runs.
                rt.set_login_phase("approve".into());
                rt.set_login_message("Approve the login on your phone or in the email.".into());
            } else {
                rt.set_login_message("Enter the code first.".into());
            }
            return;
        }
        rt.set_login_phase("working".into());
        rt.set_login_message("Checking the code…".into());
        let id = login.id;
        let code = code.to_owned();
        background(
            &self.runtime,
            move |_| flow.submit_code(&code),
            move |a, ui, result| {
                a.code_checked(
                    ui,
                    id,
                    result.unwrap_or_else(|p| Err(LoginFailure::Other(p))),
                );
            },
        );
    }

    fn code_checked(&mut self, ui: &AppWindow, id: u64, result: Result<(), LoginFailure>) {
        if !self.login_is(id) {
            return;
        }
        match result {
            // Confirmed: the wait ends with the login.
            Ok(()) => {
                self.task_log.push("code accepted", false);
                self.login_wait();
            }
            Err(failure @ LoginFailure::WrongCode(_)) => {
                self.task_log
                    .push(&format!("ERROR {}", failure.detail()), true);
                let rt = ui.global::<Rt>();
                rt.set_login_phase("guard".into());
                rt.set_login_message(failure.message().into());
            }
            Err(failure) => self.login_failed(ui, &failure),
        }
        self.refresh_log(ui);
    }

    /// Install, update or uninstall the open game.
    fn download(&mut self, ui: &AppWindow, verb: &'static str) {
        let game = ui.global::<Store>().get_detail().item.id.to_string();
        let label = match verb {
            "install" => "Installing",
            "update" => "Updating",
            _ => "Uninstalling",
        };
        self.task(
            ui,
            (verb, label),
            &format!("downloads::{verb}({game:?})"),
            Then::Downloads,
            verb != "uninstall",
            move |runtime, report, cancel| {
                let on_event = move |event: InstallEvent| report.install_event(event);
                match verb {
                    "install" => runtime.install(&game, &on_event, cancel).map(drop),
                    "update" => runtime.update(&game, &on_event, cancel).map(drop),
                    _ => {
                        let gone = runtime.uninstall(&game)?;
                        let what = if gone.removed {
                            "removed"
                        } else {
                            "not installed"
                        };
                        return Ok(vec![format!("{}: {what}", gone.game)]);
                    }
                }?;
                // The install events said it all.
                Ok(Vec::new())
            },
        );
    }

    /// Runs `work` as the open game's task `(kind, label)`: the notice, the
    /// strip and the log follow it. `work` returns the lines to log when it
    /// ends well.
    fn task(
        &mut self,
        ui: &AppWindow,
        (kind, label): (&str, &str),
        header: &str,
        then: Then,
        cancellable: bool,
        work: impl FnOnce(&dyn Runtime, Reporter, &AtomicBool) -> anyhow::Result<Vec<String>>
        + Send
        + 'static,
    ) {
        if self.task.is_some() {
            return;
        }
        self.pause_preload();
        let id = self.next_id();
        let cancel = Arc::new(AtomicBool::new(false));
        self.task = Some(Task {
            id,
            kind: kind.to_owned(),
            then,
            cancel: cancellable.then(|| cancel.clone()),
        });
        self.task_log = Log::default();
        self.task_log.push(header, false);
        let rt = ui.global::<Rt>();
        rt.set_task_state("running".into());
        let item = ui.global::<Store>().get_detail().item;
        rt.set_task_game(item.id);
        rt.set_task_name(item.name);
        rt.set_task_toast_closed(false);
        rt.set_task_label(format!("{label}…").into());
        rt.set_task_progress(-1.0);
        rt.set_task_kind(kind.into());
        rt.set_task_amounts(SharedString::default());
        self.refresh_log(ui);
        self.publish_tray(ui);
        background(
            &self.runtime,
            move |runtime| work(runtime, Reporter(id), &cancel),
            move |a, ui, result| a.task_done(ui, id, result),
        );
    }

    fn task_done(
        &mut self,
        ui: &AppWindow,
        id: u64,
        result: Result<anyhow::Result<Vec<String>>, String>,
    ) {
        let Some(task) = self.task.take_if(|t| t.id == id) else {
            return;
        };
        let rt = ui.global::<Rt>();
        let label = rt.get_task_label().trim_end_matches('…').to_owned();
        match result {
            Ok(Ok(lines)) => {
                for line in &lines {
                    self.task_log.push(line, false);
                }
                rt.set_task_state("ok".into());
                rt.set_task_label(format!("{label}: done").into());
                rt.set_task_progress(-1.0);
                match task.then {
                    Then::Profiles => self.refresh_profiles(ui),
                    Then::Downloads => self.refresh_installed(),
                    Then::Nothing => {}
                }
            }
            Ok(Err(error)) if is_cancelled(&error) => {
                self.task_log.push("— cancelled", false);
                rt.set_task_state("cancelled".into());
                rt.set_task_label(
                    if matches!(task.kind.as_str(), "install" | "update") {
                        format!("{label}: cancelled; Install picks up where it stopped")
                    } else {
                        format!("{label}: cancelled")
                    }
                    .into(),
                );
                rt.set_task_progress(-1.0);
                self.refresh_installed();
            }
            Ok(Err(error)) => {
                let error = format!("{error:#}");
                self.task_log.push(&format!("ERROR {error}"), true);
                rt.set_task_state("error".into());
                rt.set_task_label(format!("{label} failed: {error}").into());
            }
            Err(panic) => {
                self.task_log.push(&panic, true);
                rt.set_task_state("error".into());
                rt.set_task_label(format!("{label} failed: {panic}").into());
            }
        }
        self.start_preload();
        // Logout, Steam Cloud: the Steam state may have changed.
        self.refresh_steam();
        self.refresh_log(ui);
        self.publish_tray(ui);
    }

    fn client(&mut self, ui: &AppWindow, start: bool, id: &str) {
        if self.client_busy {
            return;
        }
        self.client_busy = true;
        let verb = if start { "start" } else { "stop" };
        ui.global::<Rt>()
            .set_clients_message(format!("{verb} {id}…").into());
        let id = id.to_owned();
        if start && self.interactive.contains(&id) {
            // It needs a terminal: the API refuses to start it, the CLI runs
            // it (a failed spawn posts `Event::Failed`).
            let args = ["client".to_owned(), "start".into(), id];
            self.client_job = runtime::spawn(&args, post(Kind::Client));
            return;
        }
        let bin = runtime::binary();
        background(
            &self.runtime,
            move |runtime| {
                let on_event = |event: ClientEvent| {
                    let text = client_line(event);
                    on_ui(move |_, ui| ui.global::<Rt>().set_clients_message(text.into()));
                };
                if start {
                    let never = AtomicBool::new(false);
                    runtime
                        .client_ensure(&id, &bin, &on_event, &never)
                        .map(|ready| match ready {
                            Ready::External => {
                                format!("client {id}: ready (started outside stdgames)")
                            }
                            Ready::Managed => format!("client {id}: ready"),
                        })
                } else {
                    runtime
                        .client_stop(&id, &on_event)
                        .map(|outcome| stopped_line(&id, outcome))
                }
            },
            |a, ui, result| {
                a.client_busy = false;
                let text = flat(result).unwrap_or_else(|error| error);
                ui.global::<Rt>().set_clients_message(text.into());
                a.refresh_clients();
            },
        );
    }

    /// Events of the subprocesses: the launch, and clients that need a terminal.
    fn event(&mut self, ui: &AppWindow, kind: Kind, event: Event) {
        let rt = ui.global::<Rt>();
        match (kind, event) {
            (Kind::Run, Event::Line(stream, text)) => {
                if stream == Stream::Out && text.starts_with("command:") && !self.stopping {
                    rt.set_run_state("running".into());
                }
                let before = self.activity.clone();
                match self.activity.line(&text) {
                    // `curl -#` redraws its bar: one line in the log, not hundreds.
                    Seen::Progress => self.run_log.progress(&text),
                    Seen::Step => self.run_log.push(&text, false),
                    Seen::Other => self.run_log.push(&text, is_error(stream, &text)),
                }
                if self.activity != before {
                    self.show_activity(ui);
                }
            }
            (Kind::Run, Event::Prompt(text)) => self.run_log.push(&text, false),
            (Kind::Run, Event::Exit(code)) => {
                self.run = None;
                let store = ui.global::<Store>();
                store.set_running(false);
                let (state, message) = match code {
                    Some(0) => ("idle", "Exited normally".to_owned()),
                    _ if self.stopping => ("idle", "Stopped".to_owned()),
                    Some(code) => (
                        "error",
                        self.run_log
                            .last_error()
                            .unwrap_or_else(|| format!("exited with code {code}")),
                    ),
                    None => ("error", "killed by a signal".to_owned()),
                };
                // The exit itself, not the message again (it is already above).
                let exit = code.map_or_else(
                    || "— killed by a signal".to_owned(),
                    |code| format!("— exit code {code}"),
                );
                self.run_log.push(&exit, state == "error");
                rt.set_run_state(state.into());
                rt.set_run_message(message.into());
                self.stopping = false;
                self.run_ended(ui);
            }
            (Kind::Run, Event::Failed(error)) => {
                self.run = None;
                ui.global::<Store>().set_running(false);
                self.run_log.push(&error, true);
                rt.set_run_state("error".into());
                rt.set_run_message(error.into());
                self.run_ended(ui);
            }

            (Kind::Client, Event::Line(_, text) | Event::Prompt(text)) => {
                rt.set_clients_message(text.into());
            }
            (Kind::Client, Event::Exit(_)) => {
                self.client_busy = false;
                self.client_job = None;
                self.refresh_clients();
            }
            (Kind::Client, Event::Failed(error)) => {
                self.client_busy = false;
                self.client_job = None;
                rt.set_clients_message(error.into());
                self.refresh_clients();
            }
        }
        if kind == Kind::Run {
            self.refresh_log(ui);
        }
    }

    /// After the launch's exit: nothing downloads anymore; a quit waiting
    /// for it goes on.
    fn run_ended(&mut self, ui: &AppWindow) {
        self.activity = Activity::default();
        self.show_activity(ui);
        if self.quitting {
            let _ = slint::quit_event_loop();
        } else {
            self.start_preload();
        }
    }

    fn refresh_log(&self, ui: &AppWindow) {
        let rt = ui.global::<Rt>();
        let (title, log) = match self.shown_log {
            Some(Shown::Run) => ("Launch log", &self.run_log),
            Some(Shown::Task) => ("Last action", &self.task_log),
            None => return,
        };
        rt.set_log_title(title.into());
        rt.set_log_text(
            log.lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
        );
        rt.set_log(model(log.lines.clone()));
    }

    fn refresh_steam(&self) {
        background(
            &self.runtime,
            |runtime| runtime.steam_account(),
            |_, ui, result| {
                let account = flat(result).unwrap_or_else(|error| {
                    // A login file that does not read: not connected.
                    eprintln!("Steam login: {error}");
                    None
                });
                let rt = ui.global::<Rt>();
                rt.set_steam_connected(account.is_some());
                rt.set_steam_account(account.map(|a| a.account).unwrap_or_default().into());
            },
        );
    }

    fn refresh_settings(&self) {
        self.refresh_steam();
        self.refresh_clients();
        self.refresh_installed();
        self.refresh_storages();
    }

    fn refresh_clients(&self) {
        background(
            &self.runtime,
            |runtime| runtime.client_status(),
            |a, ui, result| {
                let rt = ui.global::<Rt>();
                match result {
                    Ok(clients) => {
                        a.interactive = clients
                            .iter()
                            .filter(|c| c.interactive)
                            .map(|c| c.id.clone())
                            .collect();
                        let rows: Vec<ClientRow> = clients
                            .iter()
                            .map(|c| ClientRow {
                                id: c.id.as_str().into(),
                                name: client_name(&c.id).into(),
                                initial: c
                                    .id
                                    .chars()
                                    .take(1)
                                    .collect::<String>()
                                    .to_uppercase()
                                    .into(),
                                state: c.state.to_string().into(),
                                running: c.state.is_running(),
                                outside: c.state == ClientState::ReadyExternal,
                            })
                            .collect();
                        if rt.get_clients_message().ends_with('…') {
                            rt.set_clients_message(SharedString::new());
                        }
                        rt.set_clients(model(rows));
                    }
                    Err(error) => rt.set_clients_message(error.into()),
                }
            },
        );
    }

    fn refresh_installed(&self) {
        background(
            &self.runtime,
            |runtime| runtime.installed_games(),
            |a, ui, result| match flat(result) {
                Ok(games) => {
                    a.installed = games;
                    ui.global::<Rt>()
                        .set_downloads(model(a.installed.iter().map(installed_row).collect()));
                    a.show_install(ui);
                }
                Err(error) => ui.global::<Rt>().set_downloads_message(error.into()),
            },
        );
    }

    fn refresh_storages(&self) {
        background(
            &self.runtime,
            |runtime| runtime.storage_report(),
            |a, ui, result| match flat(result) {
                Ok(report) => {
                    let mut rows: Vec<StorageRow> = report
                        .storages
                        .iter()
                        .map(|s| match &s.usage {
                            Some(usage) => StorageRow {
                                name: s.name.as_str().into(),
                                path: usage.path.display().to_string().into(),
                                size: human(usage.size).into(),
                                usable: true,
                            },
                            None => StorageRow {
                                name: s.name.as_str().into(),
                                path: "none usable".into(),
                                size: format!("{:?}", s.candidates).into(),
                                usable: false,
                            },
                        })
                        .collect();
                    // The runtime's dirs outside the storages, as `stdgames storage` lists them.
                    rows.extend(report.others.iter().map(|usage| StorageRow {
                        name: "other".into(),
                        path: usage.path.display().to_string().into(),
                        size: human(usage.size).into(),
                        usable: true,
                    }));
                    a.storages = report;
                    ui.global::<Rt>().set_storages(model(rows));
                    a.show_location(ui);
                }
                Err(error) => eprintln!("storages: {error}"),
            },
        );
    }

    fn refresh_profiles(&self, ui: &AppWindow) {
        let id = self.game.id.clone();
        if id.is_empty() {
            return;
        }
        ui.global::<Rt>()
            .set_profiles_message("Reading profiles…".into());
        background(
            &self.runtime,
            move |runtime| (runtime.profiles(&id), id),
            |a, ui, result| {
                let (result, id) = match result {
                    Ok((result, id)) => (result.map_err(|e| format!("{e:#}")), Some(id)),
                    Err(panic) => (Err(panic), None),
                };
                if id.is_some_and(|id| a.game.id != id) {
                    return;
                }
                let rt = ui.global::<Rt>();
                match result {
                    Ok(profiles) => {
                        let rows: Vec<Profile> = profiles
                            .iter()
                            .map(|p| Profile {
                                name: p.name.to_string().into(),
                                size: human(p.size).into(),
                                current: p.current,
                            })
                            .collect();
                        let selected = rt.get_profile();
                        if !rows.iter().any(|p| p.name == selected) {
                            let current = rows.iter().find(|p| p.current).map(|p| p.name.clone());
                            rt.set_profile(current.unwrap_or_default());
                        }
                        rt.set_profiles_message(if rows.is_empty() {
                            "No profile yet: the first launch creates one.".into()
                        } else {
                            SharedString::new()
                        });
                        rt.set_profiles(model(rows));
                    }
                    Err(error) => {
                        rt.set_profiles(model(Vec::new()));
                        rt.set_profiles_message(error.into());
                    }
                }
            },
        );
    }

    fn show_location(&self, ui: &AppWindow) {
        let (text, missing) = self.storages.expand(&self.game.raw_location);
        let shown = if missing.is_empty() {
            text
        } else {
            format!("{text}\n(storage {} unavailable here)", missing.join(", "))
        };
        ui.global::<Rt>().set_location(shown.into());
    }

    fn show_install(&self, ui: &AppWindow) {
        let rt = ui.global::<Rt>();
        let install_id = &self.game.install_id;
        rt.set_installable(!install_id.is_empty());
        rt.set_remote_playable(self.game.remote);
        let installed = self.installed.iter().find(|g| &g.game == install_id);
        rt.set_installed(installed.is_some());
        rt.set_install_version(
            installed
                .map(|g| g.version.as_str())
                .unwrap_or_default()
                .into(),
        );
        rt.set_install_size(installed.map(|g| human(g.size)).unwrap_or_default().into());
        rt.set_install_dir(
            installed
                .map(|g| g.dir.display().to_string())
                .unwrap_or_default()
                .into(),
        );
        rt.set_install_state(
            if install_id.is_empty() {
                "Not on the game server".to_owned()
            } else if let Some(g) = installed {
                format!("{} · {}", g.version, human(g.size))
            } else {
                format!("Not installed · on the game server as `{install_id}`")
            }
            .into(),
        );
    }
}

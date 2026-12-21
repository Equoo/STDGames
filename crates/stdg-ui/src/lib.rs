//! The `STDGames` launcher UI in Slint, after the art direction (v2 mockups).
//!
//! Built into the `stdgames` binary (`stdg-cli`): `stdgames` with no command,
//! or `stdgames ui`, opens the window; `cargo run -p stdg-cli --profile gui`
//! from the workspace root takes games from `examples/games`.
//! `stdgames ui --snapshots DIR` renders frames headlessly into PNGs instead;
//! `--media-snapshots DIR` checks the game page's media against the server in
//! `$STDG_SERVER` (downloads, ffmpeg playback, clicks and keys);
//! `--select-snapshots DIR` drags a selection over the log viewer;
//! `--download-snapshots DIR` checks what the toast says and the close
//! button's setting.
//!
//! Env: `STDG_POC_AUTOSCROLL=1` scrolls and toggles the sidebar on its own,
//! `STDG_POC_AUTOPAGE=1` goes Library → game page → Home and switches theme,
//! over and over (the background transitions),
//! `STDG_POC_NO_CONTRAST=1` turns the nav sampler off,
//! `STDG_POC_NO_SPLASH=1` opens the main window directly,
//! `STDG_POC_NO_BLUR=1` the backdrop blur, `STDG_POC_TRACE=1`
//! prints each sampling, `SLINT_DEBUG_PERFORMANCE=refresh_lazy,console`
//! prints the frame rate.

// A throwaway POC: pixel math casts everywhere, no public API to document.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::many_single_char_names,
    clippy::unreadable_literal,
    // Scripted scenarios and callback wiring read best in one piece.
    clippy::too_many_lines,
    missing_docs,
    // The Slint-generated types have no Debug.
    missing_debug_implementations
)]

mod actions;
mod backend;
mod background;
mod clipboard;
mod contrast;
mod desktop;
mod fake;
mod gallery;
mod headless;
mod html;
mod images;
mod launch_progress;
mod player;
mod prefs;
mod reveal;
mod runtime;
mod state;
mod tray;
mod xembed;

use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use slint::{ComponentHandle as _, Model as _, Timer, TimerMode};

/// The Slint-generated code, which trips the workspace's clippy lints.
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo
)]
mod ui {
    slint::include_modules!();
}
use ui::{
    AboutBlock, AppWindow, Area, Chip, ClientRow, DownloadRow, GameDetail, GameItem, LogLine,
    MediaItem, Nav, Player, Profile, ProjectItem, Rt, SplashWindow, StorageRow, Store, Theme,
};

/// Opens the launcher window and runs until it closes; `args` (after
/// `stdgames ui`) may ask for headless snapshots instead.
pub fn run(args: &[String]) -> anyhow::Result<()> {
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--contrast-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_contrast(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--round13-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_round13(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--round11-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_round11(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--round10-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_round10(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--round9-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_round9(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--round8-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_round8(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--round7-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_round7(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--runtime-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_runtime(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--media-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_media(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--select-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_select(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--download-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_download(Path::new(dir));
    }
    if let Some(dir) = args
        .iter()
        .position(|a| a == "--logo-snapshots")
        .and_then(|i| args.get(i + 1))
    {
        return headless::run_logo(Path::new(dir));
    }

    slint::BackendSelector::new()
        .renderer_name("skia".into())
        .select()
        .context("select the winit + Skia backend")?;
    // The Wayland app id / X11 class, to find the windows in `hyprctl clients`.
    slint::set_xdg_app_id("stdgames").context("set the app id")?;
    desktop::install();
    let splash = (std::env::var_os("STDG_POC_NO_SPLASH").is_none())
        .then(SplashWindow::new)
        .transpose()?;
    if let Some(splash) = &splash {
        splash.show()?;
    }
    let (ui, _state) = build_ui()?;
    install_close(&ui);
    // Frame rate: SLINT_DEBUG_PERFORMANCE=refresh_lazy,console
    // (the rendering notifier never fires with the Skia wgpu surface).
    if std::env::var_os("STDG_POC_NO_CONTRAST").is_none() {
        install_sampler(&ui, std::env::var_os("STDG_POC_TRACE").is_some());
    }
    if std::env::var_os("STDG_POC_AUTOSCROLL").is_some() {
        install_autoscroll(&ui);
    }
    if std::env::var_os("STDG_POC_AUTOPAGE").is_some() {
        install_autopage(&ui);
    }
    match &splash {
        Some(splash) => run_splash(splash, &ui),
        None => ui.show()?,
    }
    // Runs until Quit (the tray's, or the close button without a tray):
    // with a tray, the window may be hidden and the launcher still runs.
    slint::run_event_loop_until_quit()?;
    player::stop();
    tray::remove();
    Ok(())
}

thread_local! {
    /// The main window, for the tray's "Show" (on the UI thread).
    static MAIN: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
}

/// Shows the main window again (from the tray).
pub(crate) fn show_window() {
    MAIN.with(|main| {
        let Some(ui) = main.borrow().as_ref().and_then(slint::Weak::upgrade) else {
            return;
        };
        ui.window().set_minimized(false);
        if let Err(error) = ui.show() {
            eprintln!("could not show the window: {error}");
        }
    });
}

/// The tray icon, and the close button: hides the window in the tray when
/// there is one (and Settings keep it so), else quits, stopping a running
/// game first.
fn install_close(ui: &AppWindow) {
    MAIN.with(|main| *main.borrow_mut() = Some(ui.as_weak()));
    let store = ui.global::<Store>();
    store.set_tray_available(tray::install());
    store.set_close_to_tray(prefs::load().close_to_tray);
    store.on_set_close_to_tray({
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                ui.global::<Store>().set_close_to_tray(on);
            }
            let mut prefs = prefs::load();
            prefs.close_to_tray = on;
            prefs::save(&prefs);
        }
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        let to_tray = weak
            .upgrade()
            .is_some_and(|ui| ui.global::<Store>().get_close_to_tray());
        // No video plays behind a hidden window.
        player::stop();
        if !(to_tray && tray::available()) {
            actions::quit();
        }
        slint::CloseRequestResponse::HideWindow
    });
}

/// Plays the launch animation, then opens `ui`: at the end, or on a click.
fn run_splash(splash: &SplashWindow, ui: &AppWindow) {
    const DURATION: Duration = Duration::from_secs(5);
    let started = Instant::now();
    let finish = Rc::new({
        let splash = splash.as_weak();
        let ui = ui.as_weak();
        let done = Cell::new(false);
        move || {
            if done.replace(true) {
                return;
            }
            // Main first, then the splash: never zero windows, or the event loop ends.
            if let Some(ui) = ui.upgrade()
                && let Err(error) = ui.show()
            {
                eprintln!("could not open the main window: {error}");
            }
            if let Some(splash) = splash.upgrade() {
                let _ = splash.hide();
            }
        }
    });
    splash.on_skip({
        let finish = finish.clone();
        move || finish()
    });
    let timer = Timer::default();
    let weak = splash.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_millis(8), move || {
        let t = started.elapsed().as_secs_f32() / DURATION.as_secs_f32();
        if let Some(splash) = weak.upgrade() {
            splash.set_t(t.min(1.0));
        }
        if t >= 1.0 {
            finish();
        }
    });
    std::mem::forget(timer);
}

/// The window with the library loaded and the background following its size.
pub fn build_ui() -> anyhow::Result<(AppWindow, Rc<RefCell<state::State>>)> {
    let ui = AppWindow::new()?;
    ui.set_blur_enabled(std::env::var_os("STDG_POC_NO_BLUR").is_none());
    let started = Instant::now();
    player::install(&ui);
    let state = state::install(&ui);
    actions::install(&ui);
    eprintln!("loaded the library in {:?}", started.elapsed());
    // The blobs' sprites, once: `Backdrop` places and colors them for any
    // page, theme and window size.
    let [blob_0, blob_1, blob_2] = background::SIZES.map(|(w, h)| background::sprite(w, h));
    ui.set_blob_0(blob_0);
    ui.set_blob_1(blob_1);
    ui.set_blob_2(blob_2);
    Ok((ui, state))
}

/// Re-samples the nav backdrop whenever something under the bar changed
/// (scroll, resize, sidebar, page, game, theme), at most every 50 ms, and once
/// more when things have settled: a trailing sample `SETTLE_TICKS` ticks after
/// the last change, past the end of the sidebar and background animations, so the
/// final state is always the one sampled, whatever events an animation sends.
pub fn install_sampler(ui: &AppWindow, trace: bool) {
    const TICK: Duration = Duration::from_millis(50);
    // 550 ms: past the sidebar's 300 ms and the background's 450 ms
    // (`BackdropMetrics.duration`) animations.
    const SETTLE_TICKS: u32 = 11;
    // A snapshot renders the whole window again on the UI thread (5 to 15 ms
    // on an integrated GPU): taken every tick while the sidebar slides or the
    // page scrolls, it made frames miss the vsync. So sample once things are
    // still for QUIET_TICKS, not during the motion.
    const QUIET_TICKS: u32 = 2;
    let quiet = Rc::new(Cell::new(1));
    let settle = Rc::new(Cell::new(SETTLE_TICKS));
    ui.global::<Nav>().on_backdrop_changed({
        let (quiet, settle) = (quiet.clone(), settle.clone());
        move || {
            quiet.set(QUIET_TICKS);
            settle.set(SETTLE_TICKS);
        }
    });
    let timer = Timer::default();
    let weak = ui.as_weak();
    timer.start(TimerMode::Repeated, TICK, move || {
        let trailing = settle.get() == 1;
        settle.set(settle.get().saturating_sub(1));
        let still = quiet.get() == 1;
        quiet.set(quiet.get().saturating_sub(1));
        if !still && !trailing {
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        // Sampled and applied in one go, on this thread: no result computed
        // for an older state can land after a newer one.
        match contrast::update(&ui) {
            Ok(sample) if trace => eprintln!(
                "contrast{}: {} snapshot {:?}",
                if trailing { " (trailing)" } else { "" },
                contrast::describe(&sample),
                sample.snapshot
            ),
            Ok(_) => {}
            Err(error) => eprintln!("contrast sampling failed: {error:#}"),
        }
    });
    // The timer lives as long as the window.
    std::mem::forget(timer);
}

/// Library → a game page → Home → theme switch, one step every 1.2 s, to
/// watch the background's transitions and their frame rate hands-off.
fn install_autopage(ui: &AppWindow) {
    let weak = ui.as_weak();
    let step = Cell::new(0_u32);
    let timer = Timer::default();
    timer.start(
        TimerMode::Repeated,
        Duration::from_millis(1200),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let nav = ui.global::<Nav>();
            match step.get() % 4 {
                0 => nav.set_page(1),
                1 => {
                    let store = ui.global::<Store>();
                    if let Some(first) = store.get_sidebar_games().row_data(0) {
                        store.invoke_open_game(first.id);
                    }
                }
                2 => nav.set_page(0),
                _ => {
                    // From the middle of the window: no control was clicked.
                    let light = ui.global::<Theme>().get_light();
                    let size = ui.window().size().to_logical(ui.window().scale_factor());
                    ui.global::<Store>().invoke_set_theme(
                        !light,
                        size.width / 2.0,
                        size.height / 2.0,
                    );
                }
            }
            step.set(step.get() + 1);
        },
    );
    std::mem::forget(timer);
}

/// Scrolls the page up and down forever, collapsing and expanding the
/// sidebar every 2 s, to measure frame rate without touching the mouse.
fn install_autoscroll(ui: &AppWindow) {
    let weak = ui.as_weak();
    let started = Instant::now();
    let timer = Timer::default();
    ui.global::<Nav>().set_page(1);
    timer.start(TimerMode::Repeated, Duration::from_millis(4), move || {
        let Some(ui) = weak.upgrade() else { return };
        let t = started.elapsed().as_secs_f32();
        let phase = (t * 0.5).fract();
        let triangle = if phase < 0.5 {
            phase * 2.0
        } else {
            2.0 - phase * 2.0
        };
        let nav = ui.global::<Nav>();
        nav.set_scroll_y(-triangle * ui.get_max_scroll());
        let collapsed = !((t / 2.0) as u32).is_multiple_of(2);
        if nav.get_collapsed() != collapsed {
            nav.set_collapsed(collapsed);
        }
    });
    std::mem::forget(timer);
}

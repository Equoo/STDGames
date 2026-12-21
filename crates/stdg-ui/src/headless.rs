//! Renders frames without a display, through Slint's own Skia renderer.
//!
//! A minimal Slint platform: a window adapter that owns a `SkiaRenderer`
//! with no surface, so `Window::take_snapshot` falls back to a CPU raster
//! surface (same Skia code path as the window, minus the GPU), and a clock
//! that only moves when told to, to capture animations mid-way.

use std::{cell::Cell, fmt::Write as _, path::Path, rc::Rc, sync::Arc, time::Duration};

use anyhow::Context as _;
use i_slint_renderer_skia::{SkiaRenderer, SkiaSharedContext};
use slint::{
    ComponentHandle as _, LogicalPosition, Model as _, PhysicalSize, Rgba8Pixel, SharedPixelBuffer,
    platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent},
};

use crate::{
    AppWindow, Chip, Nav, Player, Rt, SplashWindow, Store, Theme, backend, contrast, fake::Fake,
    state,
};

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

type Posted = Box<dyn FnOnce() + Send>;

/// What worker threads posted with `slint::invoke_from_event_loop`, run by
/// [`advance`] (there is no event loop here).
static POSTED: std::sync::Mutex<Vec<Posted>> = std::sync::Mutex::new(Vec::new());

struct Proxy;

impl slint::platform::EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: Posted) -> Result<(), slint::EventLoopError> {
        POSTED
            .lock()
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)?
            .push(event);
        Ok(())
    }
}

fn run_posted() {
    let posted = POSTED
        .lock()
        .map(|mut posted| std::mem::take(&mut *posted))
        .unwrap_or_default();
    for event in posted {
        event();
    }
}

struct HeadlessWindow {
    window: slint::Window,
    renderer: SkiaRenderer,
    size: Cell<PhysicalSize>,
}

impl WindowAdapter for HeadlessWindow {
    fn window(&self) -> &slint::Window {
        &self.window
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn renderer(&self) -> &dyn slint::platform::Renderer {
        &self.renderer
    }

    fn set_size(&self, size: slint::WindowSize) {
        self.size.set(size.to_physical(1.0));
        self.window.dispatch_event(WindowEvent::Resized {
            size: size.to_logical(1.0),
        });
    }
}

struct HeadlessPlatform;

impl Platform for HeadlessPlatform {
    // One adapter per window: the main one and the splash.
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(Rc::new_cyclic(|weak: &std::rc::Weak<HeadlessWindow>| {
            HeadlessWindow {
                window: slint::Window::new(weak.clone()),
                renderer: SkiaRenderer::default_software(&SkiaSharedContext::default()),
                size: Cell::new(PhysicalSize::new(1440, 1080)),
            }
        }))
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.with(Cell::get)
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
        Some(Box::new(Proxy))
    }
}

/// Moves the clock and runs what is due: timers, animations.
fn advance(ms: u64) {
    run_posted();
    CLOCK.with(|clock| clock.set(clock.get() + Duration::from_millis(ms)));
    slint::platform::update_timers_and_animations();
}

fn pointer(ui: &AppWindow, x: f32, y: f32) {
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(x, y),
    });
}

fn click(ui: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    pointer(ui, x, y);
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn resize(ui: &AppWindow, width: u32, height: u32) {
    ui.window().set_size(PhysicalSize::new(width, height));
    advance(16);
}

/// The window's pixels, rendered by Skia on the CPU.
fn snapshot(window: &slint::Window) -> anyhow::Result<SharedPixelBuffer<Rgba8Pixel>> {
    window
        .take_snapshot()
        .map_err(|error| anyhow::anyhow!("take_snapshot: {error}"))
}

/// Saves a region `(x, y, width, height)` of the window.
fn save_crop(
    dir: &Path,
    name: &str,
    window: &slint::Window,
    (x, y, width, height): (u32, u32, u32, u32),
) -> anyhow::Result<()> {
    let pixels = snapshot(window)?;
    write_png(
        &dir.join(format!("{name}.png")),
        &crop(&pixels, x, y, width, height),
    )
}

/// Saves the whole window, and the header band at full resolution.
fn save(dir: &Path, name: &str, ui: &AppWindow) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let pixels = snapshot(ui.window())?;
    let rendered = started.elapsed();
    write_png(&dir.join(format!("{name}.png")), &pixels)?;
    let bar = crop(&pixels, 0, 0, pixels.width(), 160);
    write_png(&dir.join(format!("{name}-bar.png")), &bar)?;
    println!("{name}: rendered in {rendered:?}");
    Ok(())
}

fn page(ui: &AppWindow, page: i32, collapsed: bool) {
    let nav = ui.global::<Nav>();
    nav.set_page(page);
    nav.set_collapsed(collapsed);
    nav.set_scroll_y(0.0);
    advance(400);
    // A first frame: pages report their width on `init`, and the chips wrap
    // after it (a window would simply draw the next frame).
    let _ = ui.window().take_snapshot();
    advance(16);
}

fn install_platform(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    // Never the user's prefs (favorites, theme) nor network downloads.
    let home = std::env::temp_dir().join(format!("stdg-poc-headless-{}", std::process::id()));
    set_env("XDG_CONFIG_HOME", &home.join("config"));
    set_env("STDG_POC_NO_DOWNLOAD", Path::new("1"));
    // Never the real runtime either: the fake one, in memory.
    backend::set(Arc::new(Fake::new(&home.join("fake"))));
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .map_err(|error| anyhow::anyhow!("set_platform: {error}"))
}

/// Lets `ms` pass in 16 ms frames, so timers (the sampler) and animations run
/// as they would in a window.
fn frames(ui: &AppWindow, ms: u64) {
    for _ in 0..ms / 16 {
        advance(16);
        // A window draws each frame; `changed` handlers run around it.
        let _ = ui.window().take_snapshot();
    }
}

/// What the nav labels show now.
fn tones(ui: &AppWindow, label: &str) {
    let tone = |dark: bool| if dark { "dark" } else { "light" };
    let theme = if ui.global::<Theme>().get_light() {
        "light"
    } else {
        "dark"
    };
    println!(
        "{label}: theme {theme}, sidebar {}px -> text HOME {} LIBRARY {} SETTINGS {}",
        ui.get_sidebar_width(),
        tone(ui.get_home_dark()),
        tone(ui.get_library_dark()),
        tone(ui.get_settings_dark())
    );
}

/// Regression for the nav contrast: theme switches during the sidebar
/// animation, dark heroes in the light theme, bright heroes in the dark one.
/// The real sampler runs (its timer on the fake clock) and traces each sample.
/// Then the game page at several widths.
pub fn run_contrast(dir: &Path) -> anyhow::Result<()> {
    install_platform(dir)?;
    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    resize(&ui, 1440, 1000);
    pointer(&ui, 5000.0, 5000.0);
    crate::install_sampler(&ui, true);
    let switch = |name: &str, light: bool, collapse: bool| -> anyhow::Result<()> {
        println!(
            "--- {name}: theme -> {}, collapsed -> {collapse}, in the same frame",
            if light { "light" } else { "dark" }
        );
        ui.global::<Theme>().set_light(light);
        ui.global::<Nav>().set_collapsed(collapse);
        frames(&ui, 160);
        tones(&ui, &format!("{name} mid-animation"));
        save(dir, &format!("{name}-mid"), &ui)?;
        frames(&ui, 640);
        tones(&ui, &format!("{name} settled"));
        save(dir, &format!("{name}-after"), &ui)
    };

    page(&ui, 2, false);
    frames(&ui, 600);
    tones(&ui, "start");
    save(dir, "a0-dark-open", &ui)?;
    switch("a1-dark-to-light-collapse", true, true)?;
    switch("a2-light-to-dark-expand", false, false)?;
    switch("a3-dark-to-light-stay-open", true, false)?;
    switch("a4-light-to-dark-collapse", false, true)?;

    let open = |name: &str, scroll: f32, light: bool| -> anyhow::Result<()> {
        let id = state
            .borrow()
            .index_of(name)
            .map(|i| state.borrow().id_of(i));
        let Some(id) = id else { return Ok(()) };
        ui.global::<Theme>().set_light(light);
        ui.global::<Store>().invoke_open_game(id);
        ui.global::<Nav>().set_collapsed(true);
        frames(&ui, 400);
        ui.global::<Nav>().set_scroll_y(-scroll);
        frames(&ui, 600);
        let file = format!(
            "{}-{}",
            if light { "b-light" } else { "c-dark" },
            name.to_lowercase().replace([' ', '.'], "-")
        );
        println!("--- {file}, scrolled {scroll}px");
        tones(&ui, &file);
        save(dir, &file, &ui)
    };
    // Dark heroes under the tabs in the light theme: light text expected.
    open("Hollow Knight", 120.0, true)?;
    open("Valheim", 120.0, true)?;
    // Bright heroes in the dark theme: dark text expected.
    open("Stardew Valley", 64.0, false)?;
    open("Portal 2", 140.0, false)?;

    // The game page at several widths, sidebar open (the narrowest case).
    ui.global::<Nav>().set_scroll_y(0.0);
    ui.global::<Nav>().set_collapsed(false);
    let balatro = state
        .borrow()
        .index_of("Balatro")
        .map(|i| state.borrow().id_of(i));
    if let Some(id) = balatro {
        ui.global::<Store>().invoke_open_game(id);
    }
    for width in [1440, 1200, 1000, 860, 900] {
        resize(&ui, width, 1000);
        frames(&ui, 400);
        save(dir, &format!("game-width-{width}"), &ui)?;
    }
    ui.global::<Nav>().set_collapsed(true);
    frames(&ui, 400);
    save(dir, "game-width-900-collapsed", &ui)?;
    ui.hide()?;
    Ok(())
}

/// The header logo replaying the splash build-up on hover: open header and
/// rail, both themes, a leave mid-way, quick enter/leave, a second hover.
pub fn run_logo(dir: &Path) -> anyhow::Result<()> {
    install_platform(dir)?;
    let (ui, _state) = crate::build_ui()?;
    ui.show()?;
    resize(&ui, 1440, 1000);
    let away = |ui: &AppWindow| pointer(ui, 5000.0, 5000.0);
    away(&ui);
    page(&ui, 0, false);
    frames(&ui, 400);
    let open_box = (0, 0, 104, 64);
    let rail_box = (0, 0, 72, 64);
    let shot = |name: &str, area| save_crop(dir, name, ui.window(), area);
    shot("open-rest", open_box)?;

    // One hover, frames over the 1.2 s replay.
    pointer(&ui, 50.0, 30.0);
    let mut elapsed = 0;
    for (at, name) in [
        (32, "open-start"),
        (160, "open-letters"),
        (400, "open-bar"),
        (600, "open-games"),
        (1000, "open-shine"),
        (1300, "open-end"),
    ] {
        frames(&ui, at - elapsed);
        elapsed = at;
        shot(name, open_box)?;
    }

    // Leave mid-way: it plays on to the end instead of snapping back.
    away(&ui);
    frames(&ui, 400);
    pointer(&ui, 50.0, 30.0);
    frames(&ui, 240);
    away(&ui);
    frames(&ui, 160);
    shot("leave-mid-400ms", open_box)?;
    frames(&ui, 400);
    shot("leave-mid-800ms", open_box)?;
    frames(&ui, 600);
    shot("leave-mid-end", open_box)?;

    // Quick enter/leave while it plays: one run, no restart.
    pointer(&ui, 50.0, 30.0);
    for _ in 0..6 {
        frames(&ui, 48);
        away(&ui);
        frames(&ui, 48);
        pointer(&ui, 50.0, 30.0);
    }
    away(&ui);
    frames(&ui, 16);
    shot("jitter-576ms", open_box)?;
    frames(&ui, 800);
    shot("jitter-end", open_box)?;

    // A second hover after the end replays it.
    pointer(&ui, 50.0, 30.0);
    frames(&ui, 160);
    shot("rehover-160ms", open_box)?;
    away(&ui);
    frames(&ui, 1300);
    shot("rehover-end", open_box)?;

    // The rail size, in the light theme.
    ui.global::<Theme>().set_light(true);
    page(&ui, 0, true);
    frames(&ui, 400);
    shot("rail-light-rest", rail_box)?;
    pointer(&ui, 36.0, 28.0);
    elapsed = 0;
    for (at, name) in [
        (160, "rail-light-letters"),
        (600, "rail-light-games"),
        (1000, "rail-light-shine"),
        (1300, "rail-light-end"),
    ] {
        frames(&ui, at - elapsed);
        elapsed = at;
        shot(name, rail_box)?;
    }
    away(&ui);
    ui.hide()?;
    Ok(())
}

/// Sets an environment variable; only called before any thread is started.
fn set_env(name: &str, value: &Path) {
    // SAFETY: the headless runs set these first, single-threaded.
    #[expect(unsafe_code, reason = "set_var is unsafe since edition 2024")]
    unsafe {
        std::env::set_var(name, value);
    }
}

/// Lets real time pass (subprocesses run) in 20 ms frames, until `done` or
/// `timeout_ms`.
fn wait_for(ui: &AppWindow, timeout_ms: u64, done: impl Fn(&AppWindow) -> bool) -> bool {
    for _ in 0..timeout_ms / 20 {
        std::thread::sleep(Duration::from_millis(20));
        advance(20);
        if done(ui) {
            // A frame for what it changed, then the animations.
            let _ = ui.window().take_snapshot();
            advance(300);
            return true;
        }
    }
    false
}

/// The game the stubbed scenarios install and launch.
const BALATRO: &str = r#"install = { game = "balatro" }
app_id = "2379780"
target = { kind = "linux" }
root = "${storage.shared}/games/balatro"
executable = "balatro"
args = []

[modes.default]
enabled = true

[metadata]
name = "Balatro"
short_description = "Poker hands meet roguelike deckbuilding."
tags = ["Roguelike", "Deckbuilder"]
"#;

/// A scratch library run against the fake runtime ([`Fake`]) and, for
/// launches, `tests/stub-stdgames.sh` (never the real API or CLI):
/// symlinked `examples/games`, `games/balatro.toml` ([`BALATRO`]), data home
/// in a temp dir.
fn stub_runtime(dir: &Path, name: &str) -> anyhow::Result<()> {
    let stub = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/stub-stdgames.sh");
    let repo = std::env::current_dir()?;
    let scratch = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("games"))?;
    std::fs::create_dir_all(scratch.join("examples"))?;
    std::os::unix::fs::symlink(repo.join("examples/games"), scratch.join("examples/games"))?;
    std::fs::write(scratch.join("games/balatro.toml"), BALATRO)?;
    std::env::set_current_dir(&scratch)?;
    set_env("STDG_BIN", &stub);
    set_env("STUB_STATE", &scratch.join("stub"));
    set_env("XDG_DATA_HOME", &scratch.join("data"));
    install_platform(dir)?;
    backend::set(Arc::new(Fake::new(&scratch.join("stub"))));
    Ok(())
}

/// Mean color of a window patch `(x, y, width, height)`, as `#RRGGBB`.
fn mean_color(
    pixels: &SharedPixelBuffer<Rgba8Pixel>,
    (x, y, w, h): (u32, u32, u32, u32),
) -> String {
    let patch = crop(pixels, x, y, w, h);
    let n = patch.as_slice().len() as f64;
    let sum = patch.as_slice().iter().fold([0.0_f64; 3], |s, p| {
        [
            s[0] + f64::from(p.r),
            s[1] + f64::from(p.g),
            s[2] + f64::from(p.b),
        ]
    });
    format!(
        "#{:02X}{:02X}{:02X}",
        (sum[0] / n).round() as u8,
        (sum[1] / n).round() as u8,
        (sum[2] / n).round() as u8
    )
}

/// Round 9: the background's blobs glide between the other pages' and the
/// game page's places (and recolor on a theme switch) over
/// `BackdropMetrics.duration`: frames at 0, 25, 50, 75 and 100 % of it.
pub fn run_round9(dir: &Path) -> anyhow::Result<()> {
    const DURATION_MS: u64 = 450;
    let dir = std::path::absolute(dir)?;
    stub_runtime(&dir, "stdg-poc-round9")?;

    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    // The nav tone follows, and its trailing sample lands after the glide.
    crate::install_sampler(&ui, false);
    resize(&ui, 1440, 1000);
    pointer(&ui, 5000.0, 5000.0);
    let balatro = state
        .borrow()
        .index_of("Balatro")
        .map(|i| state.borrow().id_of(i))
        .ok_or_else(|| anyhow::anyhow!("no Balatro"))?;
    let noita = state
        .borrow()
        .index_of("Noita")
        .map(|i| state.borrow().id_of(i))
        .ok_or_else(|| anyhow::anyhow!("no Noita"))?;

    // Frame 0 is rendered right after the change (the animation starts
    // there), then one frame every quarter of the duration.
    let frames = |name: &str, change: &dyn Fn()| -> anyhow::Result<()> {
        change();
        let mut line = format!("{name}:");
        for k in 0..=4_u64 {
            if k > 0 {
                advance(DURATION_MS * k / 4 - DURATION_MS * (k - 1) / 4);
            }
            let started = std::time::Instant::now();
            let pixels = snapshot(ui.window())?;
            let rendered = started.elapsed();
            write_png(&dir.join(format!("{name}-{:03}.png", k * 25)), &pixels)?;
            // Background only: the window's left edge under the list (the
            // top-left blob) and its right edge (the right blob).
            let _ = write!(
                line,
                " {}% left {} right {} ({:.0?})",
                k * 25,
                mean_color(&pixels, (2, 400, 14, 500)),
                mean_color(&pixels, (1420, 80, 20, 900)),
                rendered
            );
        }
        println!("{line}");
        // Well past the end before the next one, in sampler-sized ticks.
        for _ in 0..12 {
            advance(50);
        }
        Ok(())
    };

    for light in [false, true] {
        let theme = if light { "light" } else { "dark" };
        ui.global::<Theme>().set_light(light);
        page(&ui, 1, false);
        for _ in 0..12 {
            advance(50);
        }
        frames(&format!("library-to-game-{theme}"), &|| {
            ui.global::<Store>().invoke_open_game(balatro.clone());
        })?;
        frames(&format!("game-to-game-{theme}"), &|| {
            ui.global::<Store>().invoke_open_game(noita.clone());
        })?;
        frames(&format!("game-to-home-{theme}"), &|| {
            let nav = ui.global::<Nav>();
            nav.set_page(0);
            nav.set_scroll_y(0.0);
        })?;
    }
    // A theme switch, the whole window cross-fading over the same time.
    page(&ui, 1, false);
    for _ in 0..12 {
        advance(50);
    }
    // As the theme cards do it, from the middle of the window (round 13
    // replaced the cross-fade with a radial reveal; its own frames are in
    // `run_round13`).
    frames("theme-light-to-dark-library", &|| {
        ui.global::<Store>().invoke_set_theme(false, 720.0, 500.0);
    })?;
    frames("theme-dark-to-light-library", &|| {
        ui.global::<Store>().invoke_set_theme(true, 720.0, 500.0);
    })?;
    ui.global::<Theme>().set_light(false);
    // Settled states, to compare with round 8's (the old full-window raster).
    page(&ui, 2, false);
    advance(600);
    save(&dir, "settled-settings-dark", &ui)?;
    ui.global::<Store>().invoke_open_game(balatro.clone());
    advance(600);
    save(&dir, "settled-game-dark", &ui)?;
    ui.hide()?;
    Ok(())
}

/// Round 8: the full-width frosted bar (Home with art under it, Settings;
/// sidebar open and closed; both themes; 1440 and 1920), with the nav tone
/// the sampler picked, and the game page's notice and menus while
/// installing, cancelled, installed, running and failed (stub CLI).
pub fn run_round8(dir: &Path) -> anyhow::Result<()> {
    let dir = std::path::absolute(dir)?;
    stub_runtime(&dir, "stdg-poc-round8")?;

    let (ui, state) = crate::build_ui()?;
    // The art direction's picks: a random pick with art.
    state.borrow_mut().design_picks();
    state::apply(&state, &ui);
    ui.show()?;
    crate::install_sampler(&ui, false);
    pointer(&ui, 5000.0, 5000.0);
    let rt = ui.global::<Rt>();
    let shot = |name: &str| save(&dir, name, &ui);
    let say = |what: &str| println!("{what}");

    for width in [1440, 1920] {
        for light in [false, true] {
            for collapsed in [false, true] {
                for (page_index, name) in [(0, "home"), (2, "settings")] {
                    resize(&ui, width, 1000);
                    ui.global::<Theme>().set_light(light);
                    page(&ui, page_index, collapsed);
                    if page_index == 0 {
                        // The random pick's art under the bar.
                        ui.global::<Nav>().set_scroll_y(-150.0);
                    }
                    // Ticks of the sampler, past its trailing sample, and
                    // the nav text's color animation.
                    for _ in 0..16 {
                        advance(50);
                    }
                    let theme = if light { "light" } else { "dark" };
                    let side = if collapsed { "collapsed" } else { "expanded" };
                    let label = format!("{name}-{width}-{theme}-{side}");
                    let tones = [
                        ui.get_home_dark(),
                        ui.get_library_dark(),
                        ui.get_settings_dark(),
                    ];
                    // What a fresh sample decides must be what is shown.
                    let sample = contrast::update(&ui)?;
                    let fresh = [
                        ui.get_home_dark(),
                        ui.get_library_dark(),
                        ui.get_settings_dark(),
                    ];
                    say(&format!(
                        "{label}: {}{}",
                        contrast::describe(&sample),
                        if tones == fresh {
                            ""
                        } else {
                            " (CHANGED by the fresh sample)"
                        }
                    ));
                    advance(300);
                    shot(&label)?;
                }
            }
        }
    }

    // The game page.
    ui.global::<Theme>().set_light(false);
    resize(&ui, 1440, 1000);
    page(&ui, 1, false);
    let open = |name: &str| {
        let id = state
            .borrow()
            .index_of(name)
            .map(|i| state.borrow().id_of(i));
        if let Some(id) = id {
            ui.global::<Store>().invoke_open_game(id);
        }
    };
    open("Balatro");
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_profiles().row_count() > 0
    });
    shot("game-install-idle")?;
    rt.invoke_install();
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_task_progress() > 0.5);
    shot("game-installing")?;
    ui.set_more_open(true);
    advance(300);
    shot("game-installing-menu")?;
    ui.set_more_open(false);
    rt.invoke_cancel_task();
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_task_state() != "running"
    });
    shot("game-install-cancelled")?;
    // The menus over the activity strip.
    for (name, set) in [
        (
            "game-cancelled-mode-menu",
            AppWindow::set_mode_open as fn(&AppWindow, bool),
        ),
        ("game-cancelled-cloud-menu", AppWindow::set_cloud_open),
        ("game-cancelled-more-menu", AppWindow::set_more_open),
    ] {
        set(&ui, true);
        advance(300);
        shot(name)?;
        set(&ui, false);
        advance(300);
    }
    rt.invoke_install();
    wait_for(&ui, 6000, |ui| ui.global::<Rt>().get_installed());
    shot("game-installed")?;
    ui.set_more_open(true);
    advance(300);
    shot("game-menu-open")?;
    ui.set_more_open(false);
    rt.invoke_play();
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_run_state() == "running"
    });
    shot("game-running")?;
    rt.invoke_stop();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_run_state() == "idle");
    shot("game-stopped")?;
    open("Noita");
    advance(300);
    rt.invoke_play();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_run_state() == "error");
    shot("game-error")?;
    ui.hide()?;
    Ok(())
}

/// Round 7: the Settings grid at four widths in both themes, and the game
/// page's split primary button (INSTALL, progress, cancel, PLAY, its menu,
/// the Uninstall confirmation, STOP), against the stub CLI.
pub fn run_round7(dir: &Path) -> anyhow::Result<()> {
    let dir = std::path::absolute(dir)?;
    stub_runtime(&dir, "stdg-poc-round7")?;

    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    // The nav tabs' tone follows the backdrop, as in the app.
    crate::install_sampler(&ui, false);
    resize(&ui, 1440, 1000);
    pointer(&ui, 5000.0, 5000.0);
    let rt = ui.global::<Rt>();
    let shot = |name: &str| save(&dir, name, &ui);
    let say = |what: &str| println!("{what}");

    // The game page: Balatro is on the (stub) game server, not installed.
    let id = state
        .borrow()
        .index_of("Balatro")
        .map(|i| state.borrow().id_of(i))
        .ok_or_else(|| anyhow::anyhow!("no Balatro"))?;
    ui.global::<Store>().invoke_open_game(id);
    wait_for(&ui, 3000, |ui| {
        let rt = ui.global::<Rt>();
        rt.get_installable() && rt.get_profiles().row_count() > 0
    });
    say(&format!(
        "balatro: installable {}, installed {}",
        rt.get_installable(),
        rt.get_installed()
    ));
    shot("game-install")?;

    // Install, then cancel it halfway: the primary button turns back to INSTALL.
    rt.invoke_install();
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_task_progress() > 0.5);
    shot("game-installing")?;
    ui.set_more_open(true);
    advance(300);
    shot("game-installing-menu")?;
    ui.set_more_open(false);
    rt.invoke_cancel_task();
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_task_state() != "running"
    });
    say(&format!(
        "cancel: {} / {}",
        rt.get_task_state(),
        rt.get_task_label()
    ));
    shot("game-install-cancelled")?;

    // Install to the end: PLAY, the menu, the uninstall confirmation.
    rt.invoke_install();
    wait_for(&ui, 6000, |ui| ui.global::<Rt>().get_installed());
    say(&format!("installed: {}", rt.get_install_state()));
    shot("game-installed-play")?;
    ui.set_more_open(true);
    advance(300);
    shot("game-menu-open")?;
    ui.set_more_open(false);
    rt.set_uninstall_open(true);
    advance(300);
    shot("game-uninstall-confirm")?;
    rt.set_uninstall_open(false);
    rt.invoke_play();
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_run_state() == "running"
    });
    shot("game-running-stop")?;
    rt.invoke_stop();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_run_state() == "idle");

    // Uninstall for real (stub): back to INSTALL.
    rt.invoke_uninstall();
    wait_for(&ui, 3000, |ui| !ui.global::<Rt>().get_installed());
    say(&format!("uninstalled: {}", rt.get_install_state()));
    // Installed again, so the Downloads panel has a row.
    rt.invoke_install();
    wait_for(&ui, 6000, |ui| ui.global::<Rt>().get_installed());

    // Settings: every panel filled, then the four widths in both themes.
    page(&ui, 2, false);
    rt.invoke_check_server();
    wait_for(&ui, 3000, |ui| {
        let rt = ui.global::<Rt>();
        rt.get_server_games().row_count() > 0 && rt.get_clients().row_count() > 0
    });
    for light in [false, true] {
        ui.global::<Theme>().set_light(light);
        for (width, height) in [(1100, 2150), (1440, 1500), (1920, 1150), (2560, 1150)] {
            resize(&ui, width, height);
            page(&ui, 2, false);
            advance(300);
            let theme = if light { "light" } else { "dark" };
            shot(&format!("settings-{width}-{theme}"))?;
        }
    }
    ui.hide()?;
    Ok(())
}

/// Round 6: the runtime wiring (launch, stop, failure and log, Steam login,
/// saves, install, cloud, downloads, clients, storages), now against
/// the fake runtime and the stub CLI for launches.
pub fn run_runtime(dir: &Path) -> anyhow::Result<()> {
    let dir = std::path::absolute(dir)?;
    stub_runtime(&dir, "stdg-poc-round6")?;

    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    // Tall: the settings panels and the game page's side column in one frame.
    resize(&ui, 1440, 1800);
    pointer(&ui, 5000.0, 5000.0);
    let rt = ui.global::<Rt>();
    let shot = |name: &str| save(&dir, name, &ui);
    let say = |what: &str| println!("{what}");

    // Settings: storages, clients, downloads, Steam not connected.
    page(&ui, 2, false);
    wait_for(&ui, 3000, |ui| {
        let rt = ui.global::<Rt>();
        rt.get_clients().row_count() > 0 && rt.get_storages().row_count() > 0
    });
    shot("settings")?;
    rt.invoke_check_server();
    rt.invoke_client_start("retroarch".into());
    wait_for(&ui, 3000, |ui| {
        let rt = ui.global::<Rt>();
        rt.get_server_games().row_count() > 0
            && rt
                .get_clients()
                .iter()
                .any(|c| c.id == "retroarch" && c.running)
    });
    page(&ui, 6, false);
    shot("launchers")?;
    page(&ui, 2, false);

    // Steam login: a wrong password, then the right one and Steam Guard.
    rt.set_login_open(true);
    advance(300);
    shot("login-form")?;
    rt.invoke_login("player".into(), "wrong".into());
    wait_for(&ui, 4000, |ui| {
        ui.global::<Rt>().get_login_phase() == "error"
    });
    say(&format!(
        "login, wrong password: {}",
        rt.get_login_message()
    ));
    shot("login-error")?;
    rt.invoke_login("player".into(), "hunter2".into());
    wait_for(&ui, 4000, |ui| {
        ui.global::<Rt>().get_login_phase() == "guard"
    });
    shot("login-guard")?;
    rt.invoke_guard("123456".into());
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_steam_connected());
    say(&format!(
        "login: connected {} as {}",
        rt.get_steam_connected(),
        rt.get_steam_account()
    ));
    shot("settings-steam-connected")?;

    // The game page: Balatro, with an install section.
    let open = |name: &str| {
        let id = state
            .borrow()
            .index_of(name)
            .map(|i| state.borrow().id_of(i));
        if let Some(id) = id {
            ui.global::<Store>().invoke_open_game(id);
        }
    };
    open("Balatro");
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_profiles().row_count() > 0
    });
    say(&format!(
        "balatro: location {:?}, profile {}, {}",
        rt.get_location(),
        rt.get_profile(),
        rt.get_install_state()
    ));
    shot("game-idle")?;

    rt.invoke_install();
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_task_progress() > 0.5);
    shot("game-installing")?;
    wait_for(&ui, 5000, |ui| ui.global::<Rt>().get_installed());
    say(&format!("install: {}", rt.get_install_state()));
    shot("game-installed")?;

    rt.invoke_new_profile("coop".into(), true);
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_profiles().row_count() == 3
    });
    rt.invoke_use_profile("coop".into());
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>()
            .get_profiles()
            .iter()
            .any(|p| p.name == "coop" && p.current)
    });
    say(&format!("profiles: selected {}", rt.get_profile()));
    shot("game-saves")?;

    rt.invoke_cloud("push".into());
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_task_state() == "error"
    });
    say(&format!("cloud push: {}", rt.get_task_label()));
    shot("game-cloud-error")?;

    rt.invoke_play();
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_run_state() == "running"
    });
    say(&format!("play: {}", rt.get_run_state()));
    shot("game-running")?;
    rt.invoke_show_log("run".into());
    advance(300);
    shot("game-running-log")?;
    rt.set_log_open(false);
    rt.invoke_stop();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_run_state() == "idle");
    say(&format!(
        "stop: {} ({})",
        rt.get_run_state(),
        rt.get_run_message()
    ));
    shot("game-stopped")?;

    // A launch that fails: the error and its log.
    open("Noita");
    advance(300);
    rt.invoke_play();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_run_state() == "error");
    say(&format!(
        "noita: {} — {}",
        rt.get_run_state(),
        rt.get_run_message()
    ));
    shot("game-error")?;
    rt.invoke_show_log("run".into());
    advance(300);
    shot("game-error-log")?;
    rt.set_log_open(false);
    ui.hide()?;
    Ok(())
}

/// Round 10: every runtime state through the fake runtime (the
/// `stdg-launcher` API's stand-in) and the stub CLI for launches. The round 6
/// states keep their names, size and order, so their images compare; the new
/// ones are in between: client stop and a terminal client, every login step
/// (rate limit, wrong code, checking, phone approval, email code, closing,
/// time-out, logout), the install log, cancel and resume,
/// update, a panicking runtime, Steam Cloud pull and cancel, uninstall.
pub fn run_round10(dir: &Path) -> anyhow::Result<()> {
    let dir = std::path::absolute(dir)?;
    stub_runtime(&dir, "stdg-poc-round10")?;

    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    // As round 6: tall, the settings panels and the game page's side column in one frame.
    resize(&ui, 1440, 1800);
    pointer(&ui, 5000.0, 5000.0);
    let rt = ui.global::<Rt>();
    let shot = |name: &str| save(&dir, name, &ui);
    let say = |what: &str| println!("{what}");
    let phase =
        |want: &'static str| move |ui: &AppWindow| ui.global::<Rt>().get_login_phase() == want;
    let login = |account: &str, password: &str| {
        rt.set_login_open(true);
        rt.invoke_login(account.into(), password.into());
    };
    let said = |what: &str| {
        say(&format!(
            "{what}: phase {}, message {:?}, connected {}",
            rt.get_login_phase(),
            rt.get_login_message(),
            rt.get_steam_connected()
        ));
    };

    // Settings: storages, clients, downloads, Steam not connected.
    page(&ui, 2, false);
    wait_for(&ui, 3000, |ui| {
        let rt = ui.global::<Rt>();
        rt.get_clients().row_count() > 0 && rt.get_storages().row_count() > 0
    });
    shot("settings")?;
    rt.invoke_check_server();
    rt.invoke_client_start("retroarch".into());
    wait_for(&ui, 3000, |ui| {
        let rt = ui.global::<Rt>();
        rt.get_server_games().row_count() > 0
            && rt
                .get_clients()
                .iter()
                .any(|c| c.id == "retroarch" && c.running)
    });
    say(&format!("client start: {}", rt.get_clients_message()));
    page(&ui, 6, false);
    shot("launchers")?;
    page(&ui, 2, false);
    // Steam login: every step the dialog tells apart.
    rt.set_login_open(true);
    advance(300);
    shot("login-form")?;
    login("player", "wrong");
    wait_for(&ui, 4000, phase("error"));
    said("wrong password");
    shot("login-error")?;
    login("player", "limited");
    wait_for(&ui, 4000, |ui| {
        ui.global::<Rt>()
            .get_login_message()
            .starts_with("Too many")
    });
    said("rate limited");
    shot("login-rate-limited")?;
    login("player", "hunter2");
    wait_for(&ui, 4000, phase("guard"));
    said("mobile code");
    shot("login-guard")?;
    rt.invoke_guard("000000".into());
    wait_for(&ui, 4000, |ui| {
        let rt = ui.global::<Rt>();
        rt.get_login_phase() == "guard" && rt.get_login_message().contains("refused")
    });
    said("wrong code");
    shot("login-wrong-code")?;
    rt.invoke_guard("123456".into());
    advance(300);
    said("code sent");
    shot("login-checking")?;
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_steam_connected());
    said("code accepted");
    shot("settings-steam-connected")?;
    rt.invoke_logout();
    wait_for(&ui, 3000, |ui| !ui.global::<Rt>().get_steam_connected());
    say(&format!(
        "logout: {} / {}",
        rt.get_task_state(),
        rt.get_task_label()
    ));
    shot("settings-logged-out")?;
    login("approve", "hunter2");
    wait_for(&ui, 4000, phase("approve"));
    said("phone approval");
    shot("login-approve")?;
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_steam_connected());
    said("approved");
    rt.invoke_logout();
    wait_for(&ui, 3000, |ui| !ui.global::<Rt>().get_steam_connected());
    login("email", "hunter2");
    wait_for(&ui, 4000, phase("guard"));
    said("email code");
    shot("login-email-code")?;
    // Closing it cancels the login: nothing comes back from it.
    rt.invoke_close_login();
    wait_for(&ui, 1000, |_| false);
    said("closed");
    shot("login-closed")?;
    login("slow", "hunter2");
    wait_for(&ui, 6000, phase("error"));
    said("no approval");
    shot("login-timed-out")?;
    login("player", "hunter2");
    wait_for(&ui, 4000, phase("guard"));
    rt.invoke_guard("123456".into());
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_steam_connected());
    rt.invoke_close_login();

    // Clients: stop, and one that needs a terminal.
    rt.invoke_client_stop("retroarch".into());
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>()
            .get_clients()
            .iter()
            .any(|c| c.id == "retroarch" && !c.running)
    });
    say(&format!("client stop: {}", rt.get_clients_message()));
    page(&ui, 6, false);
    shot("launchers-client-stopped")?;
    page(&ui, 2, false);
    // Legendary needs a terminal: `stdgames client start` (the stub).
    rt.invoke_client_start("legendary".into());
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_clients_message() == "client legendary: ready"
    });
    say(&format!("terminal client: {}", rt.get_clients_message()));
    page(&ui, 6, false);
    shot("launchers-client-terminal")?;
    page(&ui, 2, false);

    // The game page: Balatro, on the (fake) game server.
    let open = |name: &str| {
        let id = state
            .borrow()
            .index_of(name)
            .map(|i| state.borrow().id_of(i));
        if let Some(id) = id {
            ui.global::<Store>().invoke_open_game(id);
        }
    };
    let task = |what: &str| {
        say(&format!(
            "{what}: {} / {} / {}",
            rt.get_task_state(),
            rt.get_task_label(),
            rt.get_install_state()
        ));
    };
    let task_ended = |ui: &AppWindow| ui.global::<Rt>().get_task_state() != "running";
    open("Balatro");
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_profiles().row_count() > 0
    });
    say(&format!(
        "balatro: location {:?}, profile {}, {}",
        rt.get_location(),
        rt.get_profile(),
        rt.get_install_state()
    ));
    shot("game-idle")?;

    rt.invoke_install();
    wait_for(&ui, 4000, |ui| ui.global::<Rt>().get_task_progress() > 0.5);
    say(&format!(
        "installing: {:.2}, {}",
        rt.get_task_progress(),
        rt.get_task_amounts()
    ));
    shot("game-installing")?;
    rt.invoke_cancel_task();
    wait_for(&ui, 3000, task_ended);
    task("cancel");
    shot("game-install-cancelled")?;
    rt.invoke_show_log("task".into());
    advance(300);
    shot("game-install-cancelled-log")?;
    // It resumes where it stopped; its progress line updates in place.
    rt.invoke_install();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_task_progress() > 0.7);
    say(&format!(
        "resumed: {:.2}, {}",
        rt.get_task_progress(),
        rt.get_task_amounts()
    ));
    shot("game-installing-log")?;
    rt.set_log_open(false);
    wait_for(&ui, 5000, |ui| ui.global::<Rt>().get_installed());
    task("install");
    shot("game-installed")?;
    rt.invoke_show_log("task".into());
    advance(300);
    shot("game-install-log")?;
    rt.set_log_open(false);
    rt.invoke_update();
    wait_for(&ui, 3000, task_ended);
    task("update");
    shot("game-updated")?;

    rt.invoke_uninstall();
    wait_for(&ui, 3000, |ui| !ui.global::<Rt>().get_installed());
    task("uninstall");
    shot("game-uninstalled")?;
    rt.invoke_install();
    wait_for(&ui, 6000, |ui| ui.global::<Rt>().get_installed());

    rt.invoke_new_profile("coop".into(), true);
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_profiles().row_count() == 3
    });
    rt.invoke_use_profile("coop".into());
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>()
            .get_profiles()
            .iter()
            .any(|p| p.name == "coop" && p.current)
    });
    say(&format!("profiles: selected {}", rt.get_profile()));
    shot("game-saves")?;
    if cfg!(panic = "unwind") {
        // The fake panics on this name: an error state, not a crash.
        rt.invoke_new_profile("panic".into(), false);
        wait_for(&ui, 3000, task_ended);
        task("runtime panic");
        shot("game-runtime-panic")?;
    } else {
        say("runtime panic: skipped, this build aborts on panic");
    }

    rt.invoke_cloud("pull".into());
    wait_for(&ui, 3000, task_ended);
    task("cloud pull");
    shot("game-cloud-pulled")?;
    // Cancelled while it plans; not once it exchanges files.
    rt.invoke_cloud("pull".into());
    rt.invoke_cancel_task();
    wait_for(&ui, 3000, task_ended);
    task("cloud pull, cancelled");
    shot("game-cloud-cancelled")?;
    rt.invoke_cloud("pull".into());
    rt.invoke_show_log("task".into());
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>()
            .get_log()
            .iter()
            .any(|l| l.text.contains("exchanging"))
    });
    rt.invoke_cancel_task();
    wait_for(&ui, 3000, task_ended);
    task("cloud pull, cancel while exchanging");
    shot("game-cloud-exchanged-log")?;
    rt.set_log_open(false);
    rt.invoke_cloud("push".into());
    wait_for(&ui, 3000, task_ended);
    task("cloud push");
    shot("game-cloud-error")?;

    rt.invoke_play();
    wait_for(&ui, 3000, |ui| {
        ui.global::<Rt>().get_run_state() == "running"
    });
    say(&format!("play: {}", rt.get_run_state()));
    shot("game-running")?;
    rt.invoke_show_log("run".into());
    advance(300);
    shot("game-running-log")?;
    rt.set_log_open(false);
    rt.invoke_stop();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_run_state() == "idle");
    say(&format!(
        "stop: {} ({})",
        rt.get_run_state(),
        rt.get_run_message()
    ));
    shot("game-stopped")?;

    // A launch that fails: the error and its log.
    open("Noita");
    advance(300);
    rt.invoke_play();
    wait_for(&ui, 3000, |ui| ui.global::<Rt>().get_run_state() == "error");
    say(&format!(
        "noita: {} — {}",
        rt.get_run_state(),
        rt.get_run_message()
    ));
    shot("game-error")?;
    rt.invoke_show_log("run".into());
    advance(300);
    shot("game-error-log")?;
    rt.set_log_open(false);
    ui.hide()?;
    Ok(())
}

/// Lets the sampler's 50 ms ticks run `ms` of fake time, a frame each.
fn ticks(ui: &AppWindow, ms: u64) {
    for _ in 0..ms / 50 {
        advance(50);
        let _ = ui.window().take_snapshot();
    }
}

/// Stacks images vertically, a magenta line between them.
fn stack(images: &[SharedPixelBuffer<Rgba8Pixel>]) -> SharedPixelBuffer<Rgba8Pixel> {
    const GAP: u32 = 4;
    let width = images
        .iter()
        .map(SharedPixelBuffer::width)
        .max()
        .unwrap_or(1);
    let height = images.iter().map(|i| i.height() + GAP).sum::<u32>().max(1);
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let magenta = Rgba8Pixel::new(255, 0, 255, 255);
    out.make_mut_slice().fill(magenta);
    let mut top = 0;
    for image in images {
        let target = out.make_mut_slice();
        for (row, line) in image.as_slice().chunks(image.width() as usize).enumerate() {
            let start = (top + row as u32) as usize * width as usize;
            target[start..start + line.len()].copy_from_slice(line);
        }
        top += image.height() + GAP;
    }
    out
}

/// A header bar variant: dark-theme tint, light-theme tint, full width.
type Bar = (&'static str, f32, f32, bool);

/// The bar of round 7 (re-derived on today's page: tint 18% / 35%,
/// starting at the sidebar's edge) and the one of rounds 8 to 10.
const ROUND7_BAR: Bar = ("round7", 0.18, 0.35, false);
const ROUND8_BAR: Bar = ("before", 0.62, 0.72, true);

/// Round 11: the nav tabs' adaptive tone. Each scene with the round 7 bar,
/// the round 8-10 bar and the fixed one (the window's defaults); the tint
/// options side by side; then the sampler's trailing sample after page
/// changes, background glides, theme fades and sidebar toggles.
pub fn run_round11(dir: &Path) -> anyhow::Result<()> {
    install_platform(dir)?;
    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    resize(&ui, 1440, 1000);
    pointer(&ui, 5000.0, 5000.0);
    let after: Bar = (
        "after",
        ui.get_bar_tint_dark(),
        ui.get_bar_tint_light(),
        ui.get_bar_full(),
    );
    let open = |name: &str| {
        let id = state
            .borrow()
            .index_of(name)
            .map(|i| state.borrow().id_of(i));
        if let Some(id) = id {
            ui.global::<Store>().invoke_open_game(id);
        }
    };
    // Sets a bar, samples, lets the label colors settle, returns the
    // sample's line and the frame.
    let render = |bar: Bar| -> anyhow::Result<(String, SharedPixelBuffer<Rgba8Pixel>)> {
        ui.set_bar_tint_dark(bar.1);
        ui.set_bar_tint_light(bar.2);
        ui.set_bar_full(bar.3);
        ticks(&ui, 100);
        let sample = contrast::update(&ui)?;
        ticks(&ui, 300);
        Ok((contrast::describe(&sample), snapshot(ui.window())?))
    };

    // (name, theme light, page, sidebar collapsed, featured or opened game, scroll)
    let scenes: [(&str, bool, i32, bool, &str, f32); 12] = [
        (
            "home-dark-expanded",
            false,
            0,
            false,
            "Counter-Strike 2",
            150.0,
        ),
        (
            "home-dark-collapsed",
            false,
            0,
            true,
            "Counter-Strike 2",
            150.0,
        ),
        ("home-light-expanded", true, 0, false, "Katana ZERO", 150.0),
        ("home-light-collapsed", true, 0, true, "Katana ZERO", 150.0),
        ("game-dark-neon-white", false, 3, true, "Neon White", 120.0),
        (
            "game-dark-counter-strike",
            false,
            3,
            true,
            "Counter-Strike 2",
            120.0,
        ),
        ("game-dark-portal-2", false, 3, true, "Portal 2", 120.0),
        (
            "game-light-hollow-knight",
            true,
            3,
            true,
            "Hollow Knight",
            120.0,
        ),
        (
            "game-light-stardew-valley",
            true,
            3,
            true,
            "Stardew Valley",
            120.0,
        ),
        (
            "game-light-counter-strike",
            true,
            3,
            true,
            "Counter-Strike 2",
            120.0,
        ),
        ("settings-dark", false, 2, false, "", 0.0),
        ("settings-light", true, 2, false, "", 0.0),
    ];
    let options: [Bar; 6] = [
        ("62/72", 0.62, 0.72, true),
        ("45/55", 0.45, 0.55, true),
        ("35/50", 0.35, 0.50, true),
        ("25/42", 0.25, 0.42, true),
        ("18/35", 0.18, 0.35, true),
        ("18/35 from the sidebar edge", 0.18, 0.35, false),
    ];
    let bar_crop = |frame: &SharedPixelBuffer<Rgba8Pixel>| crop(frame, 0, 0, frame.width(), 160);
    for (name, light, page_index, collapsed, game, scroll) in scenes {
        ui.global::<Theme>().set_light(light);
        if page_index == 0 {
            state.borrow_mut().feature(game);
            state::apply(&state, &ui);
        } else if page_index == 3 {
            open(game);
        }
        page(&ui, page_index, collapsed);
        ui.global::<Nav>().set_scroll_y(-scroll);
        ticks(&ui, 600);
        let mut crops = Vec::new();
        for bar in [ROUND7_BAR, ROUND8_BAR, after] {
            let (line, frame) = render(bar)?;
            println!("{name} {}: {line}", bar.0);
            let file = format!("{name}-{}", bar.0);
            write_png(&dir.join(format!("{file}.png")), &frame)?;
            write_png(&dir.join(format!("{file}-bar.png")), &bar_crop(&frame))?;
            crops.push(bar_crop(&frame));
        }
        // Round 7, before the fix, after the fix: top to bottom.
        write_png(&dir.join(format!("compare-{name}.png")), &stack(&crops))?;
        if matches!(
            name,
            "home-light-expanded" | "game-dark-neon-white" | "game-light-hollow-knight"
        ) {
            let mut crops = Vec::new();
            for bar in options {
                let (line, frame) = render(bar)?;
                println!("{name} option {}: {line}", bar.0);
                crops.push(crop(&frame, 0, 0, frame.width(), 100));
            }
            write_png(&dir.join(format!("options-{name}.png")), &stack(&crops))?;
        }
    }

    // The trailing sample, with the fixed bar: the sampler alone decides.
    ui.set_bar_tint_dark(after.1);
    ui.set_bar_tint_light(after.2);
    ui.set_bar_full(after.3);
    crate::install_sampler(&ui, false);
    let check = |name: &str| -> anyhow::Result<()> {
        // Mid transition, then past the 550 ms trailing sample.
        ticks(&ui, 150);
        save(dir, &format!("trail-{name}-mid"), &ui)?;
        ticks(&ui, 1000);
        let shown = [
            ui.get_home_dark(),
            ui.get_library_dark(),
            ui.get_settings_dark(),
        ];
        let sample = contrast::update(&ui)?;
        let fresh = [
            ui.get_home_dark(),
            ui.get_library_dark(),
            ui.get_settings_dark(),
        ];
        println!(
            "trail {name}: {}{}",
            contrast::describe(&sample),
            if shown == fresh {
                ", the trailing sample agrees"
            } else {
                ", STALE: a fresh sample changes the tones"
            }
        );
        ticks(&ui, 300);
        save(dir, &format!("trail-{name}"), &ui)
    };
    ui.global::<Theme>().set_light(false);
    state.borrow_mut().feature("Counter-Strike 2");
    state::apply(&state, &ui);
    page(&ui, 0, true);
    ticks(&ui, 1000);
    // Page change: Home to a bright game page.
    open("Neon White");
    ui.global::<Nav>().set_page(3);
    ui.global::<Nav>().set_scroll_y(-120.0);
    check("page-home-to-neon-white")?;
    // Background glide: another game, dark hero.
    open("Hollow Knight");
    ui.global::<Nav>().set_scroll_y(-120.0);
    check("glide-to-hollow-knight")?;
    open("Counter-Strike 2");
    ui.global::<Nav>().set_scroll_y(-120.0);
    check("glide-to-counter-strike")?;
    // Theme fades.
    ui.global::<Theme>().set_light(true);
    check("theme-to-light")?;
    open("Hollow Knight");
    ui.global::<Nav>().set_scroll_y(-120.0);
    check("light-glide-to-hollow-knight")?;
    ui.global::<Theme>().set_light(false);
    check("theme-to-dark")?;
    // Sidebar toggles: the tabs slide over other parts of the page.
    ui.global::<Nav>().set_collapsed(false);
    check("sidebar-expand")?;
    open("Neon White");
    ui.global::<Nav>().set_scroll_y(-120.0);
    ui.global::<Nav>().set_collapsed(true);
    check("sidebar-collapse")?;
    // Back to Settings.
    ui.global::<Nav>().set_page(2);
    ui.global::<Nav>().set_scroll_y(0.0);
    check("page-to-settings")?;
    ui.hide()?;
    Ok(())
}

/// Shrinks a frame by `factor` (box filter), for contact sheets.
fn shrink(pixels: &SharedPixelBuffer<Rgba8Pixel>, factor: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    let (w, h) = (pixels.width() / factor, pixels.height() / factor);
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let source = pixels.as_slice();
    let n = factor * factor;
    for (index, pixel) in out.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (index as u32 % w, index as u32 / w);
        let mut sum = [0_u32; 4];
        for dy in 0..factor {
            for dx in 0..factor {
                let p = source[((y * factor + dy) * pixels.width() + x * factor + dx) as usize];
                sum[0] += u32::from(p.r);
                sum[1] += u32::from(p.g);
                sum[2] += u32::from(p.b);
                sum[3] += u32::from(p.a);
            }
        }
        *pixel = Rgba8Pixel::new(
            (sum[0] / n) as u8,
            (sum[1] / n) as u8,
            (sum[2] / n) as u8,
            (sum[3] / n) as u8,
        );
    }
    out
}

/// Lays images side by side, a magenta line between them.
fn row(images: &[SharedPixelBuffer<Rgba8Pixel>]) -> SharedPixelBuffer<Rgba8Pixel> {
    const GAP: u32 = 4;
    let height = images
        .iter()
        .map(SharedPixelBuffer::height)
        .max()
        .unwrap_or(1);
    let width = images.iter().map(|i| i.width() + GAP).sum::<u32>().max(1);
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    out.make_mut_slice().fill(Rgba8Pixel::new(255, 0, 255, 255));
    let mut left = 0;
    for image in images {
        let target = out.make_mut_slice();
        for (y, line) in image.as_slice().chunks(image.width() as usize).enumerate() {
            let start = y * width as usize + left as usize;
            target[start..start + line.len()].copy_from_slice(line);
        }
        left += image.width() + GAP;
    }
    out
}

/// Pixels that differ by more than 8/255 in a channel.
fn differing(a: &SharedPixelBuffer<Rgba8Pixel>, b: &SharedPixelBuffer<Rgba8Pixel>) -> usize {
    a.as_slice()
        .iter()
        .zip(b.as_slice())
        .filter(|(p, q)| p.r.abs_diff(q.r) > 8 || p.g.abs_diff(q.g) > 8 || p.b.abs_diff(q.b) > 8)
        .count()
}

/// Round 13: the nav tabs' selection animation, the background glide between
/// every page's blob layout, and the radial theme switch from each theme
/// card, with the nav tones after each transition (the real sampler runs).
pub fn run_round13(dir: &Path) -> anyhow::Result<()> {
    const TAB_MS: u64 = 280;
    const GLIDE_MS: u64 = 450;
    const REVEAL_MS: u64 = 600;
    install_platform(dir)?;
    let (ui, state) = crate::build_ui()?;
    state.borrow_mut().design_picks();
    state::apply(&state, &ui);
    ui.show()?;
    resize(&ui, 1440, 1000);
    pointer(&ui, 5000.0, 5000.0);
    crate::install_sampler(&ui, false);
    let nav = ui.global::<Nav>();
    let theme_name = |ui: &AppWindow| {
        if ui.global::<Theme>().get_light() {
            "light"
        } else {
            "dark"
        }
    };
    let balatro = state
        .borrow()
        .index_of("Balatro")
        .map(|i| state.borrow().id_of(i))
        .ok_or_else(|| anyhow::anyhow!("no Balatro"))?;
    // Past every transition and the sampler's trailing sample, then the
    // tones shown against a fresh sample.
    let settle = |name: &str| -> anyhow::Result<()> {
        ticks(&ui, 1200);
        let shown = [
            ui.get_home_dark(),
            ui.get_library_dark(),
            ui.get_settings_dark(),
        ];
        let sample = contrast::update(&ui)?;
        let fresh = [
            ui.get_home_dark(),
            ui.get_library_dark(),
            ui.get_settings_dark(),
        ];
        println!(
            "  tones after {name}: {}{}",
            contrast::describe(&sample),
            if shown == fresh {
                ", the trailing sample agrees"
            } else {
                ", STALE: a fresh sample changes them"
            }
        );
        ticks(&ui, 300);
        Ok(())
    };
    // Frames of one transition at the given times (ms after the change,
    // frame 0 rendered right after it), saved as `name-NNN` (percent) plus a
    // contact sheet of the header band or of the shrunk window.
    let frames = |name: &str,
                  total: u64,
                  percents: &[u64],
                  bar: bool,
                  change: &dyn Fn()|
     -> anyhow::Result<Vec<SharedPixelBuffer<Rgba8Pixel>>> {
        change();
        let mut at = 0;
        let mut shots = Vec::new();
        for &percent in percents {
            let target = total * percent / 100;
            if target > at {
                advance(target - at);
                at = target;
            }
            let pixels = snapshot(ui.window())?;
            write_png(&dir.join(format!("{name}-{percent:03}.png")), &pixels)?;
            if bar {
                write_png(
                    &dir.join(format!("{name}-{percent:03}-bar.png")),
                    &crop(&pixels, 0, 0, 640, 64),
                )?;
            }
            shots.push(pixels);
        }
        let sheet: Vec<_> = if bar {
            shots.iter().map(|p| crop(p, 0, 0, 640, 64)).collect()
        } else {
            shots.iter().map(|p| shrink(p, 4)).collect()
        };
        write_png(&dir.join(format!("sheet-{name}.png")), &row(&sheet))?;
        println!("{name}: frames at {percents:?} % of {total} ms");
        Ok(shots)
    };

    // 1. The nav tabs: the underline slides and resizes, the labels ease.
    for light in [false, true] {
        ui.global::<Theme>().set_light(light);
        page(&ui, 0, false);
        settle("start")?;
        let t = theme_name(&ui);
        frames(
            &format!("tabs-{t}-home-to-library"),
            TAB_MS,
            &[0, 50, 100],
            true,
            &|| {
                nav.set_page(1);
            },
        )?;
        settle("HOME to LIBRARY")?;
        frames(
            &format!("tabs-{t}-library-to-settings"),
            TAB_MS,
            &[0, 50, 100],
            true,
            &|| nav.set_page(2),
        )?;
        settle("LIBRARY to SETTINGS")?;
        // Changes from elsewhere: a game opened from the sidebar (LIBRARY),
        // back to Home, Home's Browse library, the button gallery (no tab).
        frames(
            &format!("tabs-{t}-settings-to-game"),
            TAB_MS,
            &[0, 50, 100],
            true,
            &|| {
                ui.global::<Store>().invoke_open_game(balatro.clone());
            },
        )?;
        settle("a game opened from the sidebar")?;
        frames(
            &format!("tabs-{t}-game-to-home"),
            TAB_MS,
            &[0, 50, 100],
            true,
            &|| {
                nav.set_page(0);
            },
        )?;
        settle("back to Home")?;
        frames(
            &format!("tabs-{t}-browse-library"),
            TAB_MS,
            &[0, 50, 100],
            true,
            &|| {
                nav.set_page(1);
            },
        )?;
        settle("Browse library")?;
        frames(
            &format!("tabs-{t}-to-gallery"),
            TAB_MS,
            &[0, 50, 100],
            true,
            &|| {
                nav.set_page(4);
            },
        )?;
        ticks(&ui, 600);
    }

    // 2. The background glides between the pages' layouts.
    for light in [false, true] {
        ui.global::<Theme>().set_light(light);
        page(&ui, 0, false);
        settle("start")?;
        let t = theme_name(&ui);
        let percents = [0, 25, 50, 75, 100];
        frames(
            &format!("glide-{t}-home-to-library"),
            GLIDE_MS,
            &percents,
            false,
            &|| {
                nav.set_page(1);
            },
        )?;
        settle("Home to Library")?;
        frames(
            &format!("glide-{t}-library-to-settings"),
            GLIDE_MS,
            &percents,
            false,
            &|| nav.set_page(2),
        )?;
        settle("Library to Settings")?;
        frames(
            &format!("glide-{t}-settings-to-game"),
            GLIDE_MS,
            &percents,
            false,
            &|| {
                ui.global::<Store>().invoke_open_game(balatro.clone());
            },
        )?;
        settle("Settings to the game page")?;
        frames(
            &format!("glide-{t}-game-to-home"),
            GLIDE_MS,
            &percents,
            false,
            &|| {
                nav.set_page(0);
                nav.set_scroll_y(0.0);
            },
        )?;
        settle("the game page to Home")?;
    }

    // 3. The radial theme switch, from each theme card (Settings, 1440 ×
    // 1000, sidebar open: Dark at (450, 350), Light at (730, 350)).
    ui.global::<Theme>().set_light(false);
    page(&ui, 2, false);
    settle("start")?;
    for (name, x, y) in [
        ("reveal-dark-to-light-from-light-card", 730.0, 350.0),
        ("reveal-light-to-dark-from-dark-card", 450.0, 350.0),
    ] {
        let before = snapshot(ui.window())?;
        let started = std::time::Instant::now();
        let shots = frames(name, REVEAL_MS, &[0, 25, 50, 75, 97, 100], false, &|| {
            click(&ui, x, y);
        })?;
        pointer(&ui, 5000.0, 5000.0);
        println!(
            "  {name}: click to the 100 % frame {:?} (the click's snapshots plus 6 frames, \
             headless CPU raster); pixels changed at 0 %: {}, from 97 % to 100 %: {}; theme now {}",
            started.elapsed(),
            differing(&before, &shots[0]),
            differing(&shots[4], &shots[5]),
            theme_name(&ui)
        );
        settle(name)?;
        save(dir, &format!("{name}-settled"), &ui)?;
    }
    // The click itself: what it costs before the first frame.
    for (x, y) in [(730.0, 350.0), (450.0, 350.0)] {
        let started = std::time::Instant::now();
        click(&ui, x, y);
        println!(
            "click on the theme card at ({x}, {y}): handler {:?}",
            started.elapsed()
        );
        ticks(&ui, 800);
        pointer(&ui, 5000.0, 5000.0);
        settle("the reveal")?;
    }
    ui.hide()?;
    Ok(())
}

pub fn run(dir: &Path) -> anyhow::Result<()> {
    install_platform(dir)?;

    let (ui, state) = crate::build_ui()?;
    state.borrow_mut().design_picks();
    state::apply(&state, &ui);
    ui.show()?;
    // Park the pointer outside everything.
    let park = |ui: &AppWindow| pointer(ui, 5000.0, 5000.0);
    park(&ui);

    // The four pages at the design's sizes.
    resize(&ui, 1440, 1080);
    page(&ui, 0, false);
    save(dir, "home", &ui)?;
    resize(&ui, 1440, 1480);
    page(&ui, 1, false);
    save(dir, "library", &ui)?;
    // The first card hovered, the second game running, in both themes.
    {
        let store = ui.global::<Store>();
        let running = store.get_running_id();
        if let Some(second) = store.get_library_games().row_data(1) {
            store.set_running_id(second.id);
            store.set_running(true);
        }
        pointer(&ui, 400.0, 420.0);
        frames(&ui, 500);
        save(dir, "library-hover", &ui)?;
        ui.global::<Theme>().set_light(true);
        frames(&ui, 500);
        save(dir, "library-hover-light", &ui)?;
        ui.global::<Theme>().set_light(false);
        store.set_running(false);
        store.set_running_id(running);
        park(&ui);
        frames(&ui, 500);
    }
    // The 42 projects (none unless a `projects/` dir is around).
    page(&ui, 5, false);
    save(dir, "projects", &ui)?;
    page(&ui, 6, false);
    frames(&ui, 600);
    save(dir, "launchers", &ui)?;
    // The tag chips wrapping into the panel's width, folded then all shown.
    let more = || {
        ui.global::<Store>().invoke_chip_clicked(crate::ui::Chip {
            label: "+ more".into(),
            selected: false,
            more: true,
        });
        advance(50);
    };
    for width in [1100, 820] {
        resize(&ui, width, 700);
        advance(50);
        save(dir, &format!("library-tags-{width}"), &ui)?;
    }
    more();
    for width in [1440, 1100, 820] {
        resize(&ui, width, 800);
        advance(50);
        save(dir, &format!("library-tags-all-{width}"), &ui)?;
    }
    more();
    resize(&ui, 1440, 1080);
    page(&ui, 2, false);
    save(dir, "settings", &ui)?;

    // Open Balatro by clicking its sidebar row (rows start at y = 164).
    resize(&ui, 1440, 1000);
    page(&ui, 0, false);
    click(&ui, 120.0, 164.0 + 20.0);
    advance(50);
    park(&ui);
    println!(
        "clicked Balatro: page {} detail {:?}",
        ui.global::<Nav>().get_page(),
        ui.global::<Store>().get_detail().item.name
    );
    // A real window draws a frame here; without it, items created by the model
    // reset have never evaluated their animated properties, and jump.
    save(dir, "game-expanded", &ui)?;
    // Collapse with a real click on the toggle (x 220..264, y 72..116).
    click(&ui, 242.0, 94.0);
    advance(150);
    park(&ui);
    println!("sidebar mid-animation: {}px", ui.get_sidebar_width());
    save(dir, "game-collapsing", &ui)?;
    advance(400);
    println!("sidebar collapsed: {}px", ui.get_sidebar_width());
    save(dir, "game", &ui)?;

    // The rail's selection bar sliding to the fourth tile (54px pitch from
    // y = 124), then back to the first.
    click(&ui, 36.0, 124.0 + 3.0 * 54.0 + 22.0);
    advance(140);
    park(&ui);
    save(dir, "game-sidebar-sliding", &ui)?;
    advance(300);
    save(dir, "game-sidebar-slid", &ui)?;
    // Scrolled past the actions: they stick under the header.
    ui.global::<Nav>().set_scroll_y(-600.0);
    advance(300);
    save(dir, "game-stuck", &ui)?;
    ui.global::<Nav>().set_scroll_y(0.0);
    click(&ui, 36.0, 124.0 + 22.0);
    advance(400);
    park(&ui);

    // States: favorite on, mode menu, cloud menu.
    ui.global::<Store>().invoke_toggle_favorite();
    ui.set_mode_open(true);
    advance(300);
    save(dir, "game-mode-menu", &ui)?;
    ui.set_mode_open(false);
    ui.set_cloud_open(true);
    advance(300);
    save(dir, "game-cloud-menu", &ui)?;
    ui.set_cloud_open(false);
    // A game also playable from the remote storage: its menu offers it.
    ui.global::<Rt>().set_remote_playable(true);
    ui.set_more_open(true);
    advance(300);
    save(dir, "game-more-menu-remote", &ui)?;
    ui.set_more_open(false);
    ui.global::<Rt>().set_remote_playable(false);
    ui.global::<Store>().set_running(true);
    ui.global::<Store>().set_running_id(state.borrow().id_of(0));
    advance(300);
    save(dir, "game-running", &ui)?;
    ui.global::<Store>().set_running(false);

    // The button gallery, next to `Buttons.png`.
    resize(&ui, 1440, 1100);
    page(&ui, 4, true);
    save(dir, "buttons", &ui)?;

    // Hovers on the home page: PLAY (pinned), a card and a sidebar row (real pointer).
    resize(&ui, 1440, 1080);
    page(&ui, 0, false);
    ui.set_force_play(1);
    ui.set_force_nav(1);
    pointer(&ui, 400.0, 660.0);
    advance(400);
    save(dir, "home-hover", &ui)?;
    ui.set_force_play(-1);
    ui.set_force_nav(-1);
    // The row's hover sweep, frame by frame (the Deep Rock Galactic row).
    pointer(&ui, 120.0, 268.0);
    for step in 0..9 {
        save_crop(
            dir,
            &format!("sidebar-sweep-{step}"),
            ui.window(),
            (0, 244, 280, 48),
        )?;
        advance(40);
    }
    save(dir, "home-hover-sidebar", &ui)?;
    park(&ui);

    // Library: favorites now shows Balatro on home; sort menu via a real click.
    resize(&ui, 1440, 1480);
    page(&ui, 1, false);
    click(&ui, 1440.0 - 40.0 - 60.0, 64.0 + 16.0 + 34.0);
    advance(300);
    save(dir, "library-sort-menu", &ui)?;
    click(
        &ui,
        1440.0 - 40.0 - 120.0,
        64.0 + 16.0 + 34.0 + 22.0 + 8.0 + 6.0 + 60.0,
    );
    advance(300);
    park(&ui);
    println!(
        "sorted descending: {}",
        ui.global::<Store>().get_sort_descending()
    );
    // Filter on a tag by clicking the "Co-op" chip.
    click(&ui, 524.0, 195.0);
    advance(300);
    save(dir, "library-filtered", &ui)?;
    println!(
        "after clicking a chip: {} games",
        ui.global::<Store>().get_library_games().row_count()
    );

    resize(&ui, 1440, 1080);
    page(&ui, 0, false);
    save(dir, "home-favorites", &ui)?;

    // Contrast: collapsed rail, so the nav labels sit over the page. The
    // library has little bright art; Stardew Valley's hero is sky.
    resize(&ui, 1440, 640);
    ui.global::<Store>().invoke_set_sort(true);
    ui.global::<Store>().invoke_chip_clicked(Chip {
        label: "All tags".into(),
        selected: false,
        more: false,
    });
    page(&ui, 1, true);
    scan_scroll(&ui, dir, "contrast-library")?;
    let portal = state
        .borrow()
        .index_of("Stardew Valley")
        .map(|i| state.borrow().id_of(i));
    if let Some(id) = portal {
        ui.global::<Store>().invoke_open_game(id);
        advance(400);
        println!(
            "stardew page: max scroll {} library games {}",
            ui.get_max_scroll(),
            ui.global::<Store>().get_library_games().row_count()
        );
        scan_scroll(&ui, dir, "contrast-stardew")?;
    }

    details(&ui, dir)?;
    light(&ui, dir)?;
    splash(dir)?;
    ui.hide()?;
    Ok(())
}

/// Close-ups: the logo (open and on the rail), the expanded sidebar, the nav
/// tabs and the settings title.
fn details(ui: &AppWindow, dir: &Path) -> anyhow::Result<()> {
    resize(ui, 1440, 1080);
    page(ui, 0, false);
    save_crop(dir, "logo", ui.window(), (0, 0, 104, 64))?;
    save_crop(dir, "sidebar-expanded", ui.window(), (0, 0, 300, 700))?;
    page(ui, 2, false);
    save_crop(dir, "nav-tabs", ui.window(), (0, 0, 640, 64))?;
    save_crop(dir, "settings-title", ui.window(), (280, 64, 640, 110))?;
    page(ui, 0, true);
    save_crop(dir, "logo-rail", ui.window(), (0, 0, 72, 64))?;
    Ok(())
}

/// Every page in the light theme, switched by clicking its card in Settings.
fn light(ui: &AppWindow, dir: &Path) -> anyhow::Result<()> {
    resize(ui, 1440, 1080);
    page(ui, 2, false);
    // The Light card: second theme card of the Appearance panel.
    click(ui, 730.0, 350.0);
    // Past the theme's radial reveal (`ThemeMetrics.reveal`, 600 ms).
    advance(300);
    advance(300);
    advance(300);
    pointer(ui, 5000.0, 5000.0);
    println!(
        "clicked the Light card: light = {}",
        ui.global::<Theme>().get_light()
    );
    save(dir, "light-settings", ui)?;
    page(ui, 0, false);
    save(dir, "light-home", ui)?;
    resize(ui, 1440, 1480);
    page(ui, 1, false);
    save(dir, "light-library", ui)?;
    resize(ui, 1440, 1000);
    if let Some(game) = ui.global::<Store>().get_library_games().row_data(0) {
        ui.global::<Store>().invoke_open_game(game.id);
    }
    page(ui, 3, false);
    save(dir, "light-game", ui)?;
    ui.set_mode_open(true);
    advance(300);
    save(dir, "light-game-mode-menu", ui)?;
    ui.set_mode_open(false);
    resize(ui, 1440, 1100);
    page(ui, 4, true);
    save(dir, "light-buttons", ui)?;
    ui.global::<Theme>().set_light(false);
    advance(16);
    Ok(())
}

/// The launch animation at several points, and a click that skips it.
fn splash(dir: &Path) -> anyhow::Result<()> {
    let splash = SplashWindow::new()?;
    splash.show()?;
    splash.window().set_size(PhysicalSize::new(800, 450));
    advance(16);
    for t in [0.06, 0.14, 0.22, 0.32, 0.38, 0.50, 0.66, 0.85, 0.91, 1.0] {
        splash.set_t(t);
        advance(16);
        let name = format!("splash-{:03}", (t * 100.0).round() as u32);
        let pixels = snapshot(splash.window())?;
        write_png(&dir.join(format!("{name}.png")), &pixels)?;
        if t >= 1.0 {
            // Transparent window: the rounded corners must be see-through.
            let corner = pixels.as_slice()[0].a;
            let center = pixels.as_slice()[(225 * 800 + 400) as usize].a;
            println!("splash corners alpha {corner}, center alpha {center}");
        }
    }
    let skipped = Rc::new(Cell::new(false));
    splash.on_skip({
        let skipped = skipped.clone();
        move || skipped.set(true)
    });
    let position = LogicalPosition::new(400.0, 225.0);
    let button = PointerEventButton::Left;
    let window = splash.window();
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    println!("splash click skips: {}", skipped.get());
    splash.hide()?;
    Ok(())
}

/// Scrolls the page step by step, sampling the nav backdrop at each step, then
/// renders the brightest and the darkest positions.
fn scan_scroll(ui: &AppWindow, dir: &Path, prefix: &str) -> anyhow::Result<()> {
    let nav = ui.global::<Nav>();
    let max_scroll = ui.get_max_scroll();
    let mut brightest = (0.0_f32, f32::MIN);
    let mut darkest = (0.0_f32, f32::MAX);
    let mut offset = 0.0;
    let mut sampling_total = Duration::ZERO;
    let mut samples = 0_u32;
    while offset <= max_scroll {
        nav.set_scroll_y(-offset);
        let sample = contrast::update(ui)?;
        sampling_total += sample.snapshot;
        samples += 1;
        let low = sample.luminance.iter().copied().fold(f32::MAX, f32::min);
        let high = sample.luminance.iter().copied().fold(f32::MIN, f32::max);
        if low > brightest.1 {
            brightest = (offset, low);
        }
        if high < darkest.1 {
            darkest = (offset, high);
        }
        offset += 8.0;
    }
    println!(
        "scan: {samples} samplings, mean {:?} each; brightest at {} ({:.3}), darkest at {} ({:.3})",
        sampling_total / samples.max(1),
        brightest.0,
        brightest.1,
        darkest.0,
        darkest.1
    );
    for (name, offset) in [
        (format!("{prefix}-bright"), brightest.0),
        (format!("{prefix}-dark"), darkest.0),
    ] {
        nav.set_scroll_y(-offset);
        let sample = contrast::update(ui)?;
        advance(300);
        println!(
            "{name} (scroll {offset}): luminance {:.3?} -> dark text {:?}",
            sample.luminance,
            [
                ui.get_home_dark(),
                ui.get_library_dark(),
                ui.get_settings_dark()
            ]
        );
        save(dir, &name, ui)?;
    }
    Ok(())
}

fn crop(
    pixels: &SharedPixelBuffer<Rgba8Pixel>,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let source = pixels.as_slice();
    for (row, chunk) in out.make_mut_slice().chunks_mut(width as usize).enumerate() {
        let start = ((y + row as u32) * pixels.width() + x) as usize;
        chunk.copy_from_slice(&source[start..start + width as usize]);
    }
    out
}

fn write_png(path: &Path, pixels: &SharedPixelBuffer<Rgba8Pixel>) -> anyhow::Result<()> {
    let file = std::fs::File::create(path).with_context(|| path.display().to_string())?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        pixels.width(),
        pixels.height(),
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(pixels.as_bytes())?;
    writer.finish()?;
    Ok(())
}

/// The game page's media and description against a real server
/// (`$STDG_SERVER`): pictures download, a trailer plays (ffmpeg), pauses,
/// seeks, the full-window viewer, a description loop. Downloads are on, the
/// runtime is the fake one. `STDG_MEDIA_GAME` names the game (R.E.P.O.).
pub fn run_media(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    let home = std::env::temp_dir().join(format!("stdg-poc-media-{}", std::process::id()));
    set_env("XDG_CONFIG_HOME", &home.join("config"));
    backend::set(Arc::new(Fake::new(&home.join("fake"))));
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .map_err(|error| anyhow::anyhow!("set_platform: {error}"))?;
    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    resize(&ui, 1440, 1000);
    pointer(&ui, 5000.0, 5000.0);
    let name = std::env::var("STDG_MEDIA_GAME").unwrap_or_else(|_| "R.E.P.O.".to_owned());
    let store = ui.global::<Store>();
    let player = ui.global::<Player>();
    // The server's configs and metadata arrive on worker threads.
    let found = wait_for(&ui, 30_000, |_| state.borrow().index_of(&name).is_some());
    anyhow::ensure!(found, "no game named {name}");
    let id = state
        .borrow()
        .index_of(&name)
        .map(|i| state.borrow().id_of(i))
        .ok_or_else(|| anyhow::anyhow!("no {name}"))?;
    // Hovering its card plays its trailer, until the pointer leaves.
    page(&ui, 1, false);
    pointer(&ui, 480.0, 360.0);
    frames(&ui, 100);
    anyhow::ensure!(player.get_url().is_empty(), "the preview started at once");
    let previewed = wait_for(&ui, 30_000, |ui| {
        ui.global::<Player>().get_state() == "playing"
    });
    anyhow::ensure!(previewed, "no preview: {}", player.get_error());
    let _ = wait_for(&ui, 2000, |_| false);
    save(dir, "media-card-preview", &ui)?;
    pointer(&ui, 5000.0, 5000.0);
    frames(&ui, 100);
    anyhow::ensure!(player.get_url().is_empty(), "the preview did not stop");
    println!("card preview: played, then stopped");
    store.invoke_open_game(id);
    page(&ui, 3, false);
    let loaded = |ui: &AppWindow| {
        let store = ui.global::<Store>();
        store.get_media().row_count() > 0
            && store.get_media().iter().all(|m| m.has_image)
            && store
                .get_about()
                .iter()
                .filter(|b| b.kind == "image" || b.kind == "video")
                .all(|b| b.has_image)
    };
    let all = wait_for(&ui, 90_000, loaded);
    let media = store.get_media();
    let about = store.get_about();
    println!(
        "media: {} items ({} videos), all pictures {}; about: {} blocks ({} pictures)",
        media.row_count(),
        media.iter().filter(|m| m.video).count(),
        if all { "loaded" } else { "NOT all loaded" },
        about.row_count(),
        about
            .iter()
            .filter(|b| b.kind == "image" || b.kind == "video")
            .count(),
    );
    let nav = ui.global::<Nav>();
    // The carousel ends the page; `middle` is its center once scrolled there.
    let at_carousel = -ui.get_max_scroll();
    let middle = ui.get_media_y() + at_carousel + 188.0;
    let shot = |name: &str, scroll: f32| -> anyhow::Result<()> {
        nav.set_scroll_y(scroll);
        frames(&ui, 100);
        save(dir, name, &ui)
    };
    shot("media-page", at_carousel)?;

    // By pointer and keys, as a user would (carousel at x 336..1384; going
    // forward, the shown media at x 667..1336, the previous one at 384..652).
    let key = |text: slint::platform::Key| {
        let text: slint::SharedString = text.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        frames(&ui, 50);
    };
    let wheel = |delta_y: f32| {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(1001.0, middle),
            delta_x: 0.0,
            delta_y,
        });
        frames(&ui, 1000);
    };
    nav.set_scroll_y(at_carousel);
    frames(&ui, 100);
    let count = media.row_count() as i32;
    click(&ui, 1001.0, middle);
    let clicked = wait_for(&ui, 30_000, |ui| {
        ui.global::<Player>().get_state() == "playing"
    });
    println!(
        "click the trailer: index {}, player {} ({clicked})",
        store.get_media_index(),
        player.get_state(),
    );
    click(&ui, 1001.0, middle);
    frames(&ui, 50);
    println!("click the video: {}", player.get_state());
    shot("media-click-paused", at_carousel)?;
    // The previous media, round the loop, then back: the arrows, the wheel.
    click(&ui, 518.0, middle);
    frames(&ui, 250);
    save(dir, "media-carousel-moving", &ui)?;
    frames(&ui, 1000);
    save(dir, "media-carousel-back", &ui)?;
    let back = store.get_media_index();
    anyhow::ensure!(back == count - 1, "click the neighbour: index {back}");
    // The wheel scrolls the page, never the carousel.
    wheel(60.0);
    let (index, scroll) = (store.get_media_index(), nav.get_scroll_y());
    println!("neighbour, wheel up: index {index}, page from {at_carousel} to {scroll}");
    anyhow::ensure!(index == back, "the wheel moved the carousel to {index}");
    anyhow::ensure!(scroll > at_carousel, "the wheel did not scroll the page");
    nav.set_scroll_y(at_carousel);
    frames(&ui, 100);
    // Forward again, round the loop: its own neighbour on the right.
    click(&ui, 1202.0, middle);
    frames(&ui, 1000);
    let index = store.get_media_index();
    anyhow::ensure!(index == 0, "click the next one: index {index}");
    let shown = (count - 1).min(5);
    for _ in 0..shown {
        click(&ui, 1356.0, middle);
        frames(&ui, 30);
    }
    let index = store.get_media_index();
    anyhow::ensure!(index == shown, "right arrow: index {index}, not {shown}");
    frames(&ui, 1000);
    shot("media-carousel-forward", at_carousel)?;
    // Grabbed and thrown: it follows the pointer, and clicks nothing.
    let drag = |by: f32, name: Option<&str>| -> anyhow::Result<i32> {
        let button = PointerEventButton::Left;
        let at = |x: f32| LogicalPosition::new(1001.0 + x, middle);
        let scrolled = ui.global::<Nav>().get_scroll_y();
        pointer(&ui, 1001.0, middle);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: at(0.0),
            button,
        });
        // A hand drifts: up to 24px down, past the page's own drag threshold.
        for step in 1..=10 {
            let part = step as f32 / 10.0;
            pointer(&ui, 1001.0 + by * part, middle + 24.0 * part);
            frames(&ui, 16);
        }
        if let Some(name) = name {
            save(dir, name, &ui)?;
        }
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: LogicalPosition::new(1001.0 + by, middle + 24.0),
            button,
        });
        if let Some(name) = name {
            frames(&ui, 16);
            save(dir, &format!("{name}-released"), &ui)?;
        }
        frames(&ui, 1000);
        anyhow::ensure!(!store.get_viewer_open(), "the drag clicked the media");
        anyhow::ensure!(
            (ui.global::<Nav>().get_scroll_y() - scrolled).abs() < 0.5,
            "the drag scrolled the page"
        );
        Ok(store.get_media_index())
    };
    for (by, expected, name) in [
        (-200.0, shown + 1, Some("media-drag-left")),
        (30.0, shown + 1, None),
        (200.0, shown, Some("media-drag-right")),
        (-600.0, shown + 2, None),
        (90.0, shown + 1, None),
        (90.0, shown, None),
    ] {
        let (index, expected) = (drag(by, name)?, expected % count);
        println!("drag by {by}: index {index}");
        anyhow::ensure!(index == expected, "not {expected}");
    }
    // As before the drags: going forward.
    click(&ui, 1356.0, middle);
    frames(&ui, 1000);
    store.set_media_index(shown);
    frames(&ui, 1000);
    store.set_media_index((shown + count - 1) % count);
    frames(&ui, 1000);
    click(&ui, 1356.0, middle);
    frames(&ui, 1000);
    click(&ui, 1001.0, middle);
    frames(&ui, 300);
    println!(
        "click screenshot {}: viewer open {}",
        store.get_media_index() + 1,
        store.get_viewer_open()
    );
    key(slint::platform::Key::RightArrow);
    println!("right key: index {}", store.get_media_index());
    key(slint::platform::Key::LeftArrow);
    key(slint::platform::Key::LeftArrow);
    println!("left key twice: index {}", store.get_media_index());
    key(slint::platform::Key::Escape);
    println!("escape: viewer open {}", store.get_viewer_open());
    store.set_media_index(0);
    pointer(&ui, 5000.0, 5000.0);
    frames(&ui, 200);

    // A trailer, with sound.
    let trailer = media
        .iter()
        .find(|m| m.video)
        .ok_or_else(|| anyhow::anyhow!("no trailer"))?;
    let started = std::time::Instant::now();
    player.invoke_play(trailer.url.clone(), false);
    let playing = wait_for(&ui, 30_000, |ui| {
        ui.global::<Player>().get_state() == "playing"
    });
    println!(
        "trailer: {} after {:?} ({})",
        player.get_state(),
        started.elapsed(),
        player.get_error()
    );
    anyhow::ensure!(playing, "the trailer did not play");
    let real = |ms: u64| {
        let _ = wait_for(&ui, ms, |_| false);
    };
    let at = player.get_position();
    real(3000);
    println!(
        "  3 s later: position {at:.2} -> {:.2} s of {:.2} s",
        player.get_position(),
        player.get_duration()
    );
    shot("media-trailer-playing", at_carousel)?;
    player.invoke_toggle();
    let paused_at = player.get_position();
    real(1500);
    println!(
        "  paused: {} at {paused_at:.2}, 1.5 s later {:.2}",
        player.get_state(),
        player.get_position()
    );
    shot("media-trailer-paused", at_carousel)?;
    player.invoke_toggle();
    real(1500);
    println!(
        "  resumed: {} at {:.2}",
        player.get_state(),
        player.get_position()
    );
    player.invoke_seek(0.5);
    let sought = wait_for(&ui, 30_000, |ui| {
        ui.global::<Player>().get_state() == "playing"
    });
    println!(
        "  seek to half: {} ({}) at {:.2} of {:.2}",
        player.get_state(),
        sought,
        player.get_position(),
        player.get_duration()
    );

    // The full-window viewer, on the trailer then on a screenshot.
    store.set_viewer_open(true);
    frames(&ui, 400);
    save(dir, "media-viewer-trailer", &ui)?;
    let shot_index = media.iter().position(|m| !m.video).unwrap_or(0);
    store.set_media_index(shot_index as i32);
    // As the arrows do: another item stops the video.
    player.invoke_stop();
    frames(&ui, 300);
    save(dir, "media-viewer-screenshot", &ui)?;
    store.set_viewer_open(false);
    frames(&ui, 200);
    shot("media-carousel-screenshot", at_carousel)?;

    // The description, and one of its muted loops.
    shot("media-description", -1500.0)?;
    if let Some(block) = about.iter().find(|b| b.kind == "video") {
        player.invoke_play(block.url.clone(), true);
        let looped = wait_for(&ui, 30_000, |ui| {
            ui.global::<Player>().get_state() == "playing"
        });
        real(2000);
        println!(
            "description loop: {} ({looped}) at {:.2} s",
            player.get_state(),
            player.get_position()
        );
        let index = about.iter().position(|b| b.url == block.url).unwrap_or(0);
        println!("  (block {index})");
        shot("media-description-loop", -1500.0)?;
    }
    // Leaving the page stops it.
    nav.set_page(1);
    frames(&ui, 200);
    println!("left the page: player state {:?}", player.get_state());
    crate::player::stop();
    Ok(())
}

/// The log viewer's text, selected by a mouse drag (one text across lines),
/// and the settings page's selectable paths.
pub fn run_select(dir: &Path) -> anyhow::Result<()> {
    install_platform(dir)?;
    let (ui, _state) = crate::build_ui()?;
    ui.show()?;
    resize(&ui, 1440, 900);
    pointer(&ui, 5000.0, 5000.0);
    page(&ui, 2, false);
    save(dir, "select-settings", &ui)?;
    let rt = ui.global::<Rt>();
    let lines: Vec<crate::LogLine> = (1..=12)
        .map(|i| crate::LogLine {
            text: format!("line {i}: /home/user/.local/share/stdgames/saves/game-{i}").into(),
            err: i == 7,
        })
        .collect();
    rt.set_log_text(
        lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .into(),
    );
    rt.set_log(slint::ModelRc::new(slint::VecModel::from(lines)));
    rt.set_log_title("Launch log".into());
    rt.set_log_open(true);
    // A real window is active when clicked; focus (and the selection) needs it.
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    frames(&ui, 200);
    save(dir, "select-log", &ui)?;
    // Drag from the first line into the fourth.
    let button = PointerEventButton::Left;
    let at = |x: f32, y: f32| LogicalPosition::new(x, y);
    pointer(&ui, 340.0, 271.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: at(340.0, 271.0),
        button,
    });
    for step in 1..=10 {
        let y = 271.0 + step as f32 * 5.0;
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: at(340.0 + step as f32 * 20.0, y),
        });
        frames(&ui, 16);
    }
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: at(540.0, 321.0),
        button,
    });
    frames(&ui, 100);
    save(dir, "select-log-selected", &ui)?;
    Ok(())
}

/// What the toast says away from the game page, and the close button's
/// setting: a game that runs, its NVIDIA driver download, an install, and
/// failures. Fails when the toast or the game page's strip says too much or
/// too little (`tests/activity.rs` runs it).
pub fn run_download(dir: &Path) -> anyhow::Result<()> {
    let dir = std::path::absolute(dir)?;
    stub_runtime(&dir, &format!("stdg-ui-activity-{}", std::process::id()))?;
    // The stub CLI fails its launch; not on the game server either.
    std::fs::write(
        "games/noita.toml",
        BALATRO
            .replace("install = { game = \"balatro\" }\n", "")
            .replace("balatro", "noita")
            .replace("Balatro", "Noita"),
    )?;
    let (ui, state) = crate::build_ui()?;
    ui.show()?;
    resize(&ui, 1440, 900);
    pointer(&ui, 5000.0, 5000.0);
    let rt = ui.global::<Rt>();
    let store = ui.global::<Store>();
    let shot = |name: &str| save(&dir, name, &ui);
    let open = |name: &str| -> anyhow::Result<()> {
        let id = state
            .borrow()
            .index_of(name)
            .map(|i| state.borrow().id_of(i))
            .with_context(|| format!("no {name}"))?;
        store.invoke_open_game(id);
        frames(&ui, 400);
        Ok(())
    };
    let go = |index: i32| {
        page(&ui, index, false);
        frames(&ui, 300);
    };
    // Whether the toast shows the launch, the task; the game page's strip.
    let expect = |what: &str, run: bool, task: bool| {
        let shown = (
            ui.get_run_toast(),
            ui.get_task_toast(),
            ui.get_strip_shown(),
        );
        anyhow::ensure!(
            shown == (run, task, false),
            "{what}: (launch, task, strip) shown {shown:?}, expected {:?}",
            (run, task, false)
        );
        Ok(())
    };
    let wait = |what: &str, done: fn(&AppWindow) -> bool| {
        anyhow::ensure!(wait_for(&ui, 8000, done), "timed out: {what}");
        Ok(())
    };
    let task_is = |ui: &AppWindow, state: &str| ui.global::<Rt>().get_task_state() == state;

    // An install, followed from another page, then its end.
    open("Balatro")?;
    rt.invoke_install();
    wait("install progress", |ui| {
        ui.global::<Rt>().get_task_progress() > 0.1
    })?;
    expect("installing, on its page", false, false)?;
    go(1);
    expect("installing, on Library", false, true)?;
    shot("download-install-library")?;
    wait("installed", |ui| ui.global::<Rt>().get_task_state() == "ok")?;
    expect("installed, on Library", false, true)?;
    shot("install-done-library")?;
    open("Balatro")?;
    go(0);
    expect("installed, seen on its page", false, false)?;

    // The game runs, its driver downloading at first.
    rt.invoke_play();
    wait("running", |ui| {
        ui.global::<Rt>().get_run_state() == "running"
    })?;
    expect("running, on Home", true, false)?;
    shot("running-home")?;
    rt.set_run_activity("Downloading the NVIDIA driver 580.95.05".into());
    rt.set_run_progress(0.42);
    advance(400);
    shot("download-home")?;
    rt.set_run_activity("Installing the NVIDIA driver".into());
    rt.set_run_progress(-1.0);
    advance(700);
    shot("download-home-installing")?;
    open("Balatro")?;
    rt.set_run_activity("Downloading the NVIDIA driver 580.95.05".into());
    rt.set_run_progress(0.73);
    advance(300);
    expect("running, on its page", false, false)?;
    shot("download-game-page")?;
    rt.set_run_activity("".into());

    // A failed install while the game runs: once on its page.
    open("Noita")?;
    expect("running, on another game's page", true, false)?;
    rt.invoke_install();
    go(0);
    wait("install failed", |ui| {
        ui.global::<Rt>().get_task_state() == "error"
    })?;
    expect("both, on Home", true, true)?;
    shot("running-and-install-failed-home")?;
    open("Balatro")?;
    expect("failed install, on another game's page", false, true)?;
    rt.invoke_stop();
    wait("stopped", |ui| ui.global::<Rt>().get_run_state() == "idle")?;
    open("Noita")?;
    anyhow::ensure!(task_is(&ui, "error"), "the failed install was forgotten");
    expect("failed install, on its page", false, false)?;
    shot("install-failed-game-page")?;

    // A failed launch replaces it.
    rt.invoke_play();
    go(0);
    wait("launch failed", |ui| {
        ui.global::<Rt>().get_run_state() == "error"
    })?;
    anyhow::ensure!(task_is(&ui, ""), "the old install error hides the launch's");
    expect("failed launch, on Home", true, false)?;
    shot("launch-failed-home")?;
    open("Noita")?;
    expect("failed launch, on its page", false, false)?;
    shot("launch-failed-game-page")?;
    go(0);
    expect("failed launch, seen on its page", false, false)?;

    store.set_tray_available(true);
    page(&ui, 2, false);
    advance(400);
    shot("settings-close-to-tray")?;
    store.set_close_to_tray(false);
    advance(300);
    shot("settings-close-quits")?;
    store.set_tray_available(false);
    advance(300);
    shot("settings-no-tray")?;
    Ok(())
}

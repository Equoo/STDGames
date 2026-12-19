//! The tray icon (a `StatusNotifierItem`, over D-Bus, through `ksni`): a
//! click shows the window, its menu shows it, stops the game or quits; its
//! tooltip says what runs and what downloads.
//!
//! With a tray, closing the window only hides it (unless turned off in
//! Settings): the launcher keeps running, and so does the game. Without one
//! (no `StatusNotifierWatcher` on the session bus, and no X11 tray either: see
//! `xembed`), closing quits as before.

use std::sync::{
    Mutex, OnceLock, PoisonError,
    mpsc::{self, Sender},
};

use image::{GenericImageView as _, imageops::FilterType};
use ksni::blocking::{Handle, TrayMethods as _};

use crate::xembed;

/// What the tray says, set from the UI thread.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// The game that runs, if any.
    pub game: Option<String>,
    /// A download or setup step of the launch, with its progress (0..1).
    pub activity: Option<(String, Option<f32>)>,
    /// An install or update, with its progress (0..1).
    pub task: Option<(String, Option<f32>)>,
}

#[derive(Debug)]
struct Tray {
    status: Status,
    icon: Vec<ksni::Icon>,
}

/// The tray that took the icon.
#[derive(Clone)]
enum Backend {
    StatusNotifier(Handle<Tray>),
    X11(xembed::Handle),
}

static HANDLE: OnceLock<Backend> = OnceLock::new();
/// To the thread that hands statuses to the tray, in order.
static UPDATES: OnceLock<Mutex<Sender<Status>>> = OnceLock::new();
/// The last status, to skip updates that change nothing (progress lines
/// come many times a second).
static LAST: Mutex<Option<Status>> = Mutex::new(None);

fn progress_text(label: &str, progress: Option<f32>) -> String {
    match progress {
        Some(p) => format!("{label} · {}%", (p * 100.0).round() as u32),
        None => format!("{label}…"),
    }
}

impl Status {
    /// One line per thing going on, empty when idle.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(game) = &self.game {
            lines.push(format!("Running {game}"));
        }
        if let Some((label, progress)) = &self.activity {
            lines.push(progress_text(label, *progress));
        }
        if let Some((label, progress)) = &self.task {
            lines.push(progress_text(label, *progress));
        }
        lines
    }
}

/// Runs `f` on the UI thread, from the tray's D-Bus thread.
pub fn on_ui(f: impl FnOnce() + Send + 'static) {
    let _ = slint::invoke_from_event_loop(f);
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "stdgames".into()
    }

    fn title(&self) -> String {
        "STDGames".into()
    }

    fn icon_name(&self) -> String {
        // The theme's icon when the pixmap cannot be shown.
        "applications-games".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let lines = self.status.lines();
        ksni::ToolTip {
            title: "STDGames".into(),
            description: if lines.is_empty() {
                "Nothing running".into()
            } else {
                lines.join("\n")
            },
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        on_ui(crate::show_window);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{StandardItem, SubMenu};
        let mut items: Vec<ksni::MenuItem<Self>> = vec![
            StandardItem {
                label: "Show STDGames".into(),
                icon_name: "window-new".into(),
                activate: Box::new(|_| on_ui(crate::show_window)),
                ..Default::default()
            }
            .into(),
        ];
        let lines = self.status.lines();
        if !lines.is_empty() {
            items.push(ksni::MenuItem::Separator);
            for line in lines {
                items.push(
                    StandardItem {
                        label: line,
                        enabled: false,
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }
        if let Some(game) = &self.status.game {
            items.push(
                StandardItem {
                    label: format!("Stop {game}"),
                    icon_name: "media-playback-stop".into(),
                    activate: Box::new(|_| on_ui(crate::actions::stop_game)),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(ksni::MenuItem::Separator);
        let quit = StandardItem {
            label: "Quit".into(),
            icon_name: "application-exit".into(),
            activate: Box::new(|_| on_ui(crate::actions::quit)),
            ..Default::default()
        };
        if self.status.game.is_some() {
            // Quitting stops the game: one more step, so it is not a slip.
            items.push(
                SubMenu {
                    label: "Quit".into(),
                    icon_name: "application-exit".into(),
                    submenu: vec![
                        StandardItem {
                            label: "Stop the game and quit".into(),
                            ..quit
                        }
                        .into(),
                    ],
                    ..Default::default()
                }
                .into(),
            );
        } else {
            items.push(quit.into());
        }
        items
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        // The panel went away (restarted?): keep the service, it comes back
        // when a watcher does.
        true
    }
}

/// The launcher's logo, squared and scaled for a panel.
pub fn logo(size: u32) -> image::RgbaImage {
    let mut square = image::RgbaImage::new(size, size);
    if let Ok(logo) = image::load_from_memory_with_format(
        include_bytes!("../ui/assets/logo-std-games.png"),
        image::ImageFormat::Png,
    ) {
        let (w, h) = logo.dimensions();
        let scale = size as f32 / w.max(h) as f32;
        let (sw, sh) = (
            ((w as f32 * scale).round() as u32).max(1),
            ((h as f32 * scale).round() as u32).max(1),
        );
        let scaled = logo.resize_exact(sw, sh, FilterType::Lanczos3).into_rgba8();
        image::imageops::overlay(
            &mut square,
            &scaled,
            i64::from((size - sw) / 2),
            i64::from((size - sh) / 2),
        );
    }
    square
}

/// The logo as ARGB32.
fn icon() -> Vec<ksni::Icon> {
    [32_u32, 64]
        .into_iter()
        .map(|size| {
            let mut data = logo(size).into_raw();
            for pixel in data.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1); // RGBA → ARGB
            }
            ksni::Icon {
                width: size as i32,
                height: size as i32,
                data,
            }
        })
        .collect()
}

/// Puts the icon in the tray. `false` when there is no tray to put it in
/// (closing the window must then quit).
pub fn install() -> bool {
    if HANDLE.get().is_some() {
        return true;
    }
    let tray = Tray {
        status: Status::default(),
        icon: icon(),
    };
    let backend = match tray.spawn() {
        Ok(handle) => Backend::StatusNotifier(handle),
        Err(error) => match xembed::spawn() {
            Ok(handle) => Backend::X11(handle),
            Err(x11) => {
                eprintln!("no tray icon: {error}; {x11}");
                return false;
            }
        },
    };
    let (send, receive) = mpsc::channel::<Status>();
    let updater = backend.clone();
    // `update` waits on the D-Bus thread: not on the UI thread.
    std::thread::spawn(move || {
        while let Ok(mut status) = receive.recv() {
            // Only the newest of a burst.
            while let Ok(newer) = receive.try_recv() {
                status = newer;
            }
            match &updater {
                Backend::StatusNotifier(handle) => {
                    handle.update(|tray| tray.status = status);
                }
                Backend::X11(handle) => handle.set_status(status),
            }
        }
    });
    let _ = UPDATES.set(Mutex::new(send));
    let _ = HANDLE.set(backend);
    true
}

/// Whether the icon is in the tray.
pub fn available() -> bool {
    match HANDLE.get() {
        Some(Backend::StatusNotifier(handle)) => !handle.is_closed(),
        Some(Backend::X11(handle)) => handle.docked(),
        None => false,
    }
}

/// Shows `status` in the tray (tooltip, menu). Cheap when nothing changed.
pub fn set_status(status: Status) {
    let Some(updates) = UPDATES.get() else { return };
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if last.as_ref() == Some(&status) {
        return;
    }
    *last = Some(status.clone());
    let _ = updates
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send(status);
}

/// Takes the icon out of the tray, before the launcher exits.
pub fn remove() {
    // The X11 one goes with the process.
    if let Some(Backend::StatusNotifier(handle)) = HANDLE.get() {
        handle.shutdown().wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tooltip_lists_what_goes_on() {
        assert_eq!(Status::default().lines(), Vec::<String>::new());
        let status = Status {
            game: Some("noita".into()),
            activity: Some(("Downloading the NVIDIA driver 580".into(), Some(0.42))),
            task: Some(("Installing repo".into(), None)),
        };
        assert_eq!(
            status.lines(),
            [
                "Running noita",
                "Downloading the NVIDIA driver 580 · 42%",
                "Installing repo…",
            ]
        );
    }

    /// Puts the icon in this session's tray for 3 s:
    /// `cargo test -p stdg-ui tray_on_the_session_bus -- --ignored`.
    #[test]
    #[ignore = "needs a desktop session with a tray"]
    fn tray_on_the_session_bus() {
        assert!(install(), "no tray in this session");
        set_status(Status {
            game: Some("noita".into()),
            activity: Some(("Downloading the NVIDIA driver 580".into(), Some(0.42))),
            task: None,
        });
        std::thread::sleep(std::time::Duration::from_secs(3));
        assert!(available());
        remove();
    }

    #[test]
    fn the_icon_is_square_argb() {
        let icons = icon();
        assert_eq!(icons.len(), 2);
        for icon in icons {
            assert_eq!(icon.width, icon.height);
            assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
        }
    }
}

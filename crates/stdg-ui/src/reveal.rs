//! The radial theme switch: the new theme spreads as a growing circle from
//! the control clicked, until it covers the window.
//!
//! One snapshot does it. `Store.set-theme` switches the theme with
//! `Theme.switching` set (theme-driven transitions jump instead of easing),
//! samples the nav tones for it, takes the snapshot, and switches back: the
//! next frame still shows the old theme, unchanged. `ui/app.slint` then grows
//! the snapshot in a circle clipped by a round `Rectangle` (GPU only) and,
//! once it covers the window, calls `theme-revealed`: the live UI switches
//! for real, with the tones sampled earlier, and the overlay goes in the same
//! frame. The contrast sampler's trailing sample follows on the new theme.

use std::{cell::Cell, rc::Rc, time::Duration};

use slint::{ComponentHandle as _, Timer};

use crate::{AppWindow, Store, Theme, contrast};

/// The nav tones: HOME, LIBRARY, 42 PROJECTS, LAUNCHERS, SETTINGS (`true` =
/// dark text).
type Tones = [bool; 5];

fn tones(ui: &AppWindow) -> Tones {
    [
        ui.get_home_dark(),
        ui.get_library_dark(),
        ui.get_projects_dark(),
        ui.get_launchers_dark(),
        ui.get_settings_dark(),
    ]
}

fn set_tones(ui: &AppWindow, [home, library, projects, launchers, settings]: Tones) {
    ui.set_home_dark(home);
    ui.set_library_dark(library);
    ui.set_projects_dark(projects);
    ui.set_launchers_dark(launchers);
    ui.set_settings_dark(settings);
}

/// Wires `Store.set-theme` and `theme-revealed`; `save` keeps the choice.
pub fn install(ui: &AppWindow, save: impl Fn() + 'static) {
    // The theme and tones the reveal ends on.
    let pending: Rc<Cell<Option<(bool, Tones)>>> = Rc::new(Cell::new(None));
    let weak = ui.as_weak();
    ui.global::<Store>().on_set_theme({
        let pending = pending.clone();
        move |light, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            let theme = ui.global::<Theme>();
            if theme.get_light() == light || pending.get().is_some() {
                return;
            }
            let old = tones(&ui);
            theme.set_switching(true);
            theme.set_light(light);
            // The tones for the new theme, so the snapshot shows them.
            if let Err(error) = contrast::update(&ui) {
                eprintln!("theme switch: {error:#}");
            }
            let new = tones(&ui);
            let snapshot = ui.window().take_snapshot();
            theme.set_light(!light);
            set_tones(&ui, old);
            match snapshot {
                Ok(pixels) => {
                    pending.set(Some((light, new)));
                    ui.set_theme_reveal_image(slint::Image::from_rgba8(pixels));
                    ui.invoke_start_theme_reveal(x, y);
                }
                // No reveal then, only the switch.
                Err(error) => {
                    eprintln!("theme switch: {error}");
                    pending.set(Some((light, new)));
                    ui.invoke_theme_revealed();
                }
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_theme_revealed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let Some((light, new)) = pending.take() else {
            return;
        };
        let theme = ui.global::<Theme>();
        theme.set_light(light);
        set_tones(&ui, new);
        save();
        // Transitions ease again once the frame without the overlay is out.
        let weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(100), move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<Theme>().set_switching(false);
            }
        });
    });
}

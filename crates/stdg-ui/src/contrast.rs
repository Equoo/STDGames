//! Nav text that stays readable over what scrolls under the bar.
//!
//! Like `sampleBackground.ts` in the web front: read the pixels behind each
//! label and pick dark text when their WCAG luminance is high. Slint has no
//! readback of the frame it just presented, so this re-renders the window
//! with `Window::take_snapshot` while the labels are hidden (`sampling`),
//! then averages the pixels under each label: the frosted, blurred backdrop
//! exactly as it is drawn.

use std::time::{Duration, Instant};

use slint::{ComponentHandle as _, Rgba8Pixel, SharedPixelBuffer};

use crate::{AppWindow, Area};

/// Over this relative luminance dark text reads better (same as the web front).
const DARK_TEXT_ABOVE: f32 = 0.179;

/// What one sampling pass found.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// Mean luminance under Home, Library, Projects, Launchers,
    /// Settings.
    pub luminance: [f32; 5],
    /// Time spent re-rendering and reading back.
    pub snapshot: Duration,
}

/// Samples the backdrop of the nav labels and sets their tone: dark text over
/// a light backdrop, light text over a dark one, in either theme.
pub fn update(ui: &AppWindow) -> anyhow::Result<Sample> {
    let started = Instant::now();
    ui.set_sampling(true);
    let snapshot = ui.window().take_snapshot();
    ui.set_sampling(false);
    let pixels = snapshot.map_err(|error| anyhow::anyhow!("take_snapshot: {error}"))?;
    let elapsed = started.elapsed();

    let scale = ui.window().scale_factor();
    let areas = [
        ui.get_home_area(),
        ui.get_library_area(),
        ui.get_projects_area(),
        ui.get_launchers_area(),
        ui.get_settings_area(),
    ];
    let luminance = areas.map(|area| mean_luminance(&pixels, &area, scale));
    ui.set_home_dark(luminance[0] > DARK_TEXT_ABOVE);
    ui.set_library_dark(luminance[1] > DARK_TEXT_ABOVE);
    ui.set_projects_dark(luminance[2] > DARK_TEXT_ABOVE);
    ui.set_launchers_dark(luminance[3] > DARK_TEXT_ABOVE);
    ui.set_settings_dark(luminance[4] > DARK_TEXT_ABOVE);
    Ok(Sample {
        luminance,
        snapshot: elapsed,
    })
}

/// `HOME 0.012 light, LIBRARY ...`: what was measured and the text tone chosen.
pub fn describe(sample: &Sample) -> String {
    ["HOME", "LIBRARY", "42 PROJECTS", "LAUNCHERS", "SETTINGS"]
        .iter()
        .zip(sample.luminance)
        .map(|(label, l)| {
            let tone = if l > DARK_TEXT_ABOVE {
                "dark text"
            } else {
                "light text"
            };
            format!("{label} {l:.3} {tone}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Mean WCAG relative luminance of the pixels under `area` (logical units).
fn mean_luminance(pixels: &SharedPixelBuffer<Rgba8Pixel>, area: &Area, scale: f32) -> f32 {
    let width = pixels.width();
    let height = pixels.height();
    let to_px = |v: f32, max: u32| ((v * scale).max(0.0) as u32).min(max);
    let (x0, x1) = (to_px(area.x, width), to_px(area.x + area.width, width));
    let (y0, y1) = (to_px(area.y, height), to_px(area.y + area.height, height));
    let data = pixels.as_slice();
    let (mut sum, mut count) = (0.0_f32, 0_u32);
    // Every other pixel is plenty for a mean.
    for y in (y0..y1).step_by(2) {
        for x in (x0..x1).step_by(2) {
            let p = data[(y * width + x) as usize];
            sum += relative_luminance(p.r, p.g, p.b);
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { sum / count as f32 }
}

/// WCAG relative luminance of an sRGB color.
fn relative_luminance(r: u8, g: u8, b: u8) -> f32 {
    fn linear(channel: u8) -> f32 {
        let c = f32::from(channel) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

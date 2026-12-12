//! The design's background: three ellipses under `filter: blur(130px)`.
//!
//! Each blurred ellipse is rasterised once, at startup, as a white sprite
//! whose alpha is its coverage (a quarter of its resolution: the blur leaves
//! no detail to lose). `ui/backdrop.slint` stretches, places and colorizes
//! the three sprites over the base color: a page change (other pages ↔ game
//! page, whose blobs sit elsewhere) or a theme change then animates their
//! geometry, colors and opacity on the GPU, with no repaint, not even on a
//! window resize.

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// `filter: blur(130px)` of the other pages' blobs (the game page's 120px
/// comes out of stretching these sprites to its slightly smaller blobs).
pub const SIGMA: f32 = 130.0;
/// Blur kept around each ellipse in its sprite: 3σ, under 0.2 % coverage
/// beyond. Must match `margin` in `ui/backdrop.slint`.
pub const MARGIN: f32 = 3.0 * SIGMA;
/// The blobs' ellipses on the other pages, which the sprites are drawn for.
/// Must match the `*-w` / `*-h` page values in `ui/backdrop.slint`.
pub const SIZES: [(f32, f32); 3] = [(820.0, 620.0), (760.0, 580.0), (880.0, 480.0)];
const DOWNSCALE: f32 = 4.0;

/// One blurred ellipse, in window pixels.
struct Blob {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// The sprite of a `width` × `height` ellipse blurred by [`SIGMA`], with
/// [`MARGIN`] around it: white, alpha = coverage.
pub fn sprite(width: f32, height: f32) -> Image {
    let blob = Blob {
        left: MARGIN,
        top: MARGIN,
        width,
        height,
    };
    let w = ((width + 2.0 * MARGIN) / DOWNSCALE).ceil() as u32;
    let h = ((height + 2.0 * MARGIN) / DOWNSCALE).ceil() as u32;
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    for (index, pixel) in buffer.make_mut_slice().iter_mut().enumerate() {
        let px = (index as u32 % w) as f32 * DOWNSCALE + DOWNSCALE / 2.0;
        let py = (index as u32 / w) as f32 * DOWNSCALE + DOWNSCALE / 2.0;
        let alpha = coverage(&blob, px, py, SIGMA);
        *pixel = Rgba8Pixel::new(255, 255, 255, (alpha * 255.0).round() as u8);
    }
    Image::from_rgba8(buffer)
}

/// How much of a Gaussian-blurred solid ellipse covers `(x, y)`: the normal
/// CDF of the (approximate) signed distance to its edge.
fn coverage(blob: &Blob, x: f32, y: f32, sigma: f32) -> f32 {
    let (a, b) = (blob.width / 2.0, blob.height / 2.0);
    let dx = x - (blob.left + a);
    let dy = y - (blob.top + b);
    let distance = dx.hypot(dy);
    let normalized = (dx / a).hypot(dy / b);
    let signed = if normalized > 0.0 {
        distance * (1.0 - 1.0 / normalized)
    } else {
        -a.min(b)
    };
    0.5 * erfc(signed / (sigma * std::f32::consts::SQRT_2))
}

/// Complementary error function (Abramowitz & Stegun 7.1.26).
fn erfc(x: f32) -> f32 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let erfc = poly * (-z * z).exp();
    if x >= 0.0 { erfc } else { 2.0 - erfc }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sprite_fades_out_inside_its_margin() {
        let blob = Blob {
            left: MARGIN,
            top: MARGIN,
            width: 820.0,
            height: 620.0,
        };
        // Center: fully covered; sprite edge: nothing left to cut off.
        assert!(coverage(&blob, MARGIN + 410.0, MARGIN + 310.0, SIGMA) > 0.99);
        assert!(coverage(&blob, 0.0, MARGIN + 310.0, SIGMA) < 0.002);
    }
}

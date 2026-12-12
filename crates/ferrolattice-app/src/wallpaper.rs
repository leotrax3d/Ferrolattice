//! The lattice wallpaper as a small repeating tile.
//!
//! Same pattern as `ferrolattice_theme::lattice_path` (45 degree lines 48 px
//! apart, a small diamond at every third crossing), but drawn once into a
//! 144 x 48 pixel image that Slint repeats. Stroking a window-sized path on
//! every frame made the software renderer drop to a few frames per second.

use ferrolattice_theme::Rgb;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

const PITCH: f32 = 48.0;
const WIDTH: u32 = 144;
const HEIGHT: u32 = 48;
/// Half-diagonal of the node diamonds.
const NODE: f32 = 6.0;
/// Line width in pixels.
const LINE: f32 = 1.0;

/// Wraps `v` into `-period/2..period/2`.
fn wrap(v: f32, period: f32) -> f32 {
    (v + period / 2.0).rem_euclid(period) - period / 2.0
}

/// Coverage (0..1) of a line of width `LINE` at distance `d` from its center.
fn coverage(d: f32) -> f32 {
    (LINE / 2.0 + 0.5 - d.abs()).clamp(0.0, 1.0)
}

/// The tile in the given line color on a transparent background.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn tile(color: Rgb) -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(WIDTH, HEIGHT);
    let sqrt2 = std::f32::consts::SQRT_2;
    for (i, pixel) in buffer.make_mut_slice().iter_mut().enumerate() {
        let i = u32::try_from(i).unwrap_or(0);
        let (x, y) = ((i % WIDTH) as f32 + 0.5, (i / WIDTH) as f32 + 0.5);
        // Distance to the nearest line of each family.
        let d1 = wrap(x - y, PITCH) / sqrt2;
        let d2 = wrap(x + y, PITCH) / sqrt2;
        // Distance to the outline of the nearest node diamond.
        let (dx, dy) = (wrap(x, WIDTH as f32), wrap(y, PITCH));
        let d3 = ((dx.abs() + dy.abs()) - NODE) / sqrt2;
        let alpha = coverage(d1).max(coverage(d2)).max(coverage(d3));
        let a = (alpha * 255.0).round() as u8;
        *pixel = Rgba8Pixel {
            r: color.r,
            g: color.g,
            b: color.b,
            a,
        };
    }
    Image::from_rgba8(buffer)
}

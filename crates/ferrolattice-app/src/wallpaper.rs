//! Chat wallpapers as small repeating tiles.
//!
//! A tile is drawn once (and again when the scheme, strength or window scale
//! factor changes) into an RGBA image that the UI repeats. Stroking a
//! window-sized path on every frame made the software renderer drop to a few
//! frames per second. Tiles are rendered at the window scale factor so lines
//! stay crisp on `HiDPI` screens; the UI shows them at their logical size.
//!
//! Two patterns exist: soft line-drawn doodles (crystals, leaves, speech
//! bubbles, sparkles, a paper plane, ...) and the old lattice of 45 degree
//! lines. All motifs are drawn here from line segments.

use ferrolattice_theme::Rgb;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Pattern kinds, as in `Theme.chat-wallpaper-kind`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Doodles,
    Gradient,
    Plain,
    Lattice,
}

impl Kind {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Gradient,
            2 => Self::Plain,
            3 => Self::Lattice,
            _ => Self::Doodles,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Doodles => 0,
            Self::Gradient => 1,
            Self::Plain => 2,
            Self::Lattice => 3,
        }
    }
}

/// A rendered tile and its size in logical pixels.
pub struct Tile {
    pub image: Image,
    pub width: f32,
    pub height: f32,
}

/// Logical edge of the doodle tile.
const DOODLE_SIDE: f32 = 240.0;
/// Logical size and pitch of the lattice tile.
const LATTICE_PITCH: f32 = 48.0;
const LATTICE_WIDTH: f32 = 144.0;
/// Half-diagonal of the lattice node diamonds.
const NODE: f32 = 6.0;

type Point = (f32, f32);
type Segment = (Point, Point);

/// Color and opacity of the pattern for a strength between 0 and 1: up to the
/// middle the pattern fades in, above it moves towards the secondary text color.
pub fn pattern_color(pattern: Rgb, text: Rgb, strength: f32) -> (Rgb, f32) {
    let s = strength.clamp(0.0, 1.0);
    let k = ((s - 0.5) * 0.5).max(0.0);
    let mix = |a: u8, b: u8| {
        let value = f32::from(a) + (f32::from(b) - f32::from(a)) * k;
        // Rounded value is within 0..=255 by construction.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = value.round().clamp(0.0, 255.0) as u8;
        byte
    };
    (
        Rgb {
            r: mix(pattern.r, text.r),
            g: mix(pattern.g, text.g),
            b: mix(pattern.b, text.b),
        },
        (s * 2.0).min(1.0),
    )
}

// ---- Motifs: polylines around (0, 0), about 12 px in each direction ----

fn polyline(points: &[Point], closed: bool, out: &mut Vec<Segment>) {
    for pair in points.windows(2) {
        out.push((pair[0], pair[1]));
    }
    if closed && points.len() > 2 {
        out.push((points[points.len() - 1], points[0]));
    }
}

/// Points of the arc of a circle, angles in degrees.
fn arc(center: Point, radius: f32, from: f32, to: f32) -> Vec<Point> {
    let steps = 10;
    (0..=steps)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let t = from + (to - from) * i as f32 / steps as f32;
            let (sin, cos) = t.to_radians().sin_cos();
            (center.0 + radius * cos, center.1 + radius * sin)
        })
        .collect()
}

fn crystal(out: &mut Vec<Segment>) {
    polyline(
        &[
            (-10.0, -4.0),
            (-5.0, -11.0),
            (5.0, -11.0),
            (10.0, -4.0),
            (0.0, 12.0),
        ],
        true,
        out,
    );
    polyline(&[(-10.0, -4.0), (10.0, -4.0)], false, out);
    polyline(&[(-5.0, -11.0), (-2.5, -4.0), (0.0, 12.0)], false, out);
    polyline(&[(5.0, -11.0), (2.5, -4.0)], false, out);
}

fn leaf(out: &mut Vec<Segment>) {
    // Two arcs meeting at the tip and the stem.
    polyline(&arc((-8.5, 0.0), 14.5, -35.0, 35.0), false, out);
    polyline(&arc((8.5, 0.0), 14.5, 145.0, 215.0), false, out);
    polyline(&[(0.0, -11.0), (0.0, 14.0)], false, out);
    polyline(&[(0.0, -2.0), (5.0, -6.0)], false, out);
    polyline(&[(0.0, 4.0), (-5.0, 0.0)], false, out);
}

fn bubble(out: &mut Vec<Segment>) {
    let mut outline = Vec::new();
    outline.extend(arc((-8.0, -5.0), 4.0, 180.0, 270.0));
    outline.extend(arc((8.0, -5.0), 4.0, 270.0, 360.0));
    outline.extend(arc((8.0, 3.0), 4.0, 0.0, 90.0));
    outline.extend([(-2.0, 7.0), (-7.0, 12.0), (-6.0, 7.0)]);
    outline.extend(arc((-8.0, 3.0), 4.0, 90.0, 180.0));
    polyline(&outline, true, out);
    polyline(&[(-6.0, -3.0), (6.0, -3.0)], false, out);
    polyline(&[(-6.0, 1.0), (2.0, 1.0)], false, out);
}

fn sparkle(out: &mut Vec<Segment>) {
    polyline(
        &[
            (0.0, -11.0),
            (2.2, -2.2),
            (11.0, 0.0),
            (2.2, 2.2),
            (0.0, 11.0),
            (-2.2, 2.2),
            (-11.0, 0.0),
            (-2.2, -2.2),
        ],
        true,
        out,
    );
}

fn plane(out: &mut Vec<Segment>) {
    polyline(
        &[(-12.0, -1.0), (12.0, -10.0), (4.0, 11.0), (0.0, 2.0)],
        true,
        out,
    );
    polyline(&[(12.0, -10.0), (0.0, 2.0)], false, out);
}

fn lattice_mark(out: &mut Vec<Segment>) {
    polyline(
        &[(0.0, -11.0), (11.0, 0.0), (0.0, 11.0), (-11.0, 0.0)],
        true,
        out,
    );
    polyline(
        &[(0.0, -5.0), (5.0, 0.0), (0.0, 5.0), (-5.0, 0.0)],
        true,
        out,
    );
}

fn moon(out: &mut Vec<Segment>) {
    polyline(&arc((0.0, 0.0), 10.0, 60.0, 300.0), false, out);
    polyline(&arc((5.0, 0.0), 8.0, 300.0, 420.0), false, out);
}

fn ring(out: &mut Vec<Segment>) {
    polyline(&arc((0.0, 0.0), 5.0, 0.0, 360.0), false, out);
    polyline(&[(-1.0, -12.0), (1.0, -12.0)], false, out);
    polyline(&[(10.0, 9.0), (12.0, 9.0)], false, out);
}

fn cross(out: &mut Vec<Segment>) {
    polyline(&[(-6.0, 0.0), (6.0, 0.0)], false, out);
    polyline(&[(0.0, -6.0), (0.0, 6.0)], false, out);
}

const MOTIFS: [fn(&mut Vec<Segment>); 10] = [
    crystal,
    leaf,
    bubble,
    sparkle,
    plane,
    lattice_mark,
    moon,
    ring,
    cross,
    leaf,
];

/// Cheap deterministic hash for placement.
fn hash(n: u32) -> u32 {
    let mut x = n.wrapping_mul(0x9E37_79B1) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x
}

/// All line segments of one doodle tile in logical pixels: motifs on a
/// staggered grid with varied rotation and size.
#[allow(clippy::cast_precision_loss)]
fn doodle_segments() -> Vec<Segment> {
    let mut out = Vec::new();
    // 6 rows of 5 motifs; odd rows shifted by half a column. 6 is even and
    // 5 columns of 48 px fill the 240 px side, so the tile repeats seamlessly.
    for row in 0..6u32 {
        for col in 0..5u32 {
            let n = row * 5 + col;
            let h = hash(n);
            let cx = col as f32 * 48.0 + (row % 2) as f32 * 24.0 + 24.0 + ((h & 7) as f32 - 3.5);
            let cy = row as f32 * 40.0 + 20.0 + (((h >> 3) & 7) as f32 - 3.5);
            let angle = ((h >> 6) % 70) as f32 - 35.0;
            let size = 0.85 + ((h >> 12) % 4) as f32 * 0.07;
            let (sin, cos) = angle.to_radians().sin_cos();
            let mut motif = Vec::new();
            MOTIFS[(hash(n * 7 + 3) as usize) % MOTIFS.len()](&mut motif);
            for ((x0, y0), (x1, y1)) in motif {
                let place = |x: f32, y: f32| {
                    (
                        cx + (x * cos - y * sin) * size,
                        cy + (x * sin + y * cos) * size,
                    )
                };
                out.push((place(x0, y0), place(x1, y1)));
            }
        }
    }
    out
}

/// Anti-aliased coverage buffer with wrap-around, so motifs and lines cut by
/// the tile edge continue on the other side.
struct Canvas {
    side_x: i32,
    side_y: i32,
    alpha: Vec<f32>,
}

impl Canvas {
    fn new(side_x: u32, side_y: u32) -> Self {
        let (side_x, side_y) = (
            i32::try_from(side_x).unwrap_or(1).max(1),
            i32::try_from(side_y).unwrap_or(1).max(1),
        );
        Self {
            side_x,
            side_y,
            alpha: vec![0.0; usize::try_from(side_x * side_y).unwrap_or(0)],
        }
    }

    fn put(&mut self, x: i32, y: i32, value: f32) {
        let (x, y) = (x.rem_euclid(self.side_x), y.rem_euclid(self.side_y));
        if let Some(cell) = self
            .alpha
            .get_mut(usize::try_from(y * self.side_x + x).unwrap_or(0))
            && value > *cell
        {
            *cell = value;
        }
    }

    /// Strokes a segment (physical pixels) of the given width.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn stroke(&mut self, ((x0, y0), (x1, y1)): Segment, width: f32) {
        let reach = width / 2.0 + 1.0;
        let (min_x, max_x) = (x0.min(x1) - reach, x0.max(x1) + reach);
        let (min_y, max_y) = (y0.min(y1) - reach, y0.max(y1) + reach);
        let (dx, dy) = (x1 - x0, y1 - y0);
        let length2 = (dx * dx + dy * dy).max(1e-6);
        for py in min_y.floor() as i32..=max_y.ceil() as i32 {
            for px in min_x.floor() as i32..=max_x.ceil() as i32 {
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let t = (((cx - x0) * dx + (cy - y0) * dy) / length2).clamp(0.0, 1.0);
                let (nx, ny) = (x0 + t * dx - cx, y0 + t * dy - cy);
                let d = (nx * nx + ny * ny).sqrt();
                let coverage = (width / 2.0 + 0.5 - d).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.put(px, py, coverage);
                }
            }
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn into_image(self, color: Rgb, opacity: f32) -> Image {
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(
            u32::try_from(self.side_x).unwrap_or(1),
            u32::try_from(self.side_y).unwrap_or(1),
        );
        for (pixel, coverage) in buffer.make_mut_slice().iter_mut().zip(&self.alpha) {
            *pixel = Rgba8Pixel {
                r: color.r,
                g: color.g,
                b: color.b,
                a: (coverage * opacity * 255.0).round() as u8,
            };
        }
        Image::from_rgba8(buffer)
    }
}

/// Doodle tile at `scale` physical pixels per logical pixel.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn doodle_tile(color: Rgb, opacity: f32, scale: f32) -> Tile {
    let side = (DOODLE_SIDE * scale).round() as u32;
    let mut canvas = Canvas::new(side, side);
    for ((x0, y0), (x1, y1)) in doodle_segments() {
        // Segments of motifs near the edge also appear shifted by a full tile.
        for (ox, oy) in [
            (0.0, 0.0),
            (DOODLE_SIDE, 0.0),
            (0.0, DOODLE_SIDE),
            (-DOODLE_SIDE, 0.0),
            (0.0, -DOODLE_SIDE),
        ] {
            canvas.stroke(
                (
                    ((x0 + ox) * scale, (y0 + oy) * scale),
                    ((x1 + ox) * scale, (y1 + oy) * scale),
                ),
                1.5 * scale,
            );
        }
    }
    Tile {
        image: canvas.into_image(color, opacity),
        width: DOODLE_SIDE,
        height: DOODLE_SIDE,
    }
}

/// Wraps `v` into `-period/2..period/2`.
fn wrap(v: f32, period: f32) -> f32 {
    (v + period / 2.0).rem_euclid(period) - period / 2.0
}

/// 45 degree lines `LATTICE_PITCH` apart with a diamond at every third
/// crossing, in a 144 x 48 logical tile.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
#[allow(clippy::many_single_char_names)]
fn lattice_tile(color: Rgb, opacity: f32, scale: f32) -> Tile {
    let (w, h) = (
        (LATTICE_WIDTH * scale).round() as u32,
        (LATTICE_PITCH * scale).round() as u32,
    );
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let sqrt2 = std::f32::consts::SQRT_2;
    let line = scale;
    let coverage = |d: f32| (line / 2.0 + 0.5 - d.abs()).clamp(0.0, 1.0);
    let (pitch, node) = (LATTICE_PITCH * scale, NODE * scale);
    for (i, pixel) in buffer.make_mut_slice().iter_mut().enumerate() {
        let i = u32::try_from(i).unwrap_or(0);
        let (x, y) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
        let d1 = wrap(x - y, pitch) / sqrt2;
        let d2 = wrap(x + y, pitch) / sqrt2;
        let (dx, dy) = (wrap(x, w as f32), wrap(y, pitch));
        let d3 = ((dx.abs() + dy.abs()) - node) / sqrt2;
        let alpha = coverage(d1).max(coverage(d2)).max(coverage(d3));
        *pixel = Rgba8Pixel {
            r: color.r,
            g: color.g,
            b: color.b,
            a: (alpha * opacity * 255.0).round() as u8,
        };
    }
    Tile {
        image: Image::from_rgba8(buffer),
        width: LATTICE_WIDTH,
        height: LATTICE_PITCH,
    }
}

/// The tile for `kind`, or `None` for kinds without a pattern.
pub fn tile(kind: Kind, color: Rgb, opacity: f32, scale: f32) -> Option<Tile> {
    let scale = scale.clamp(1.0, 4.0);
    match kind {
        Kind::Doodles => Some(doodle_tile(color, opacity, scale)),
        Kind::Lattice => Some(lattice_tile(color, opacity, scale)),
        Kind::Gradient | Kind::Plain => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: Rgb = Rgb {
        r: 10,
        g: 20,
        b: 30,
    };

    #[test]
    fn doodles_cover_a_little_and_wrap() {
        let segments = doodle_segments();
        assert!(segments.len() > 150);
        let Some(tile) = tile(Kind::Doodles, INK, 1.0, 2.0) else {
            panic!("no tile");
        };
        assert!((tile.width - 240.0).abs() < f32::EPSILON);
        assert_eq!(tile.image.size().width, 480);
        let buffer = tile.image.to_rgba8().expect("pixels");
        let opaque = buffer.as_slice().iter().filter(|p| p.a > 0).count();
        let total = buffer.as_slice().len();
        // Sparse line drawing: some ink, but far from filled.
        assert!(opaque * 100 > total, "too empty");
        assert!(opaque * 100 < total * 25, "too dense");
    }

    #[test]
    fn strength_scales_opacity_and_color() {
        let secondary = Rgb { r: 200, g: 0, b: 0 };
        let (_, weak) = pattern_color(INK, secondary, 0.25);
        let (c, strong) = pattern_color(INK, secondary, 1.0);
        assert!(weak < strong);
        assert!((strong - 1.0).abs() < f32::EPSILON);
        assert!(c.r > INK.r);
        assert_eq!(pattern_color(INK, secondary, 0.5).0, INK);
    }

    #[test]
    fn lattice_and_plain() {
        let lattice = tile(Kind::Lattice, INK, 1.0, 1.0);
        assert!(lattice.is_some_and(|t| t.image.size().width == 144));
        assert!(tile(Kind::Plain, INK, 1.0, 1.0).is_none());
        assert!(tile(Kind::Gradient, INK, 1.0, 1.0).is_none());
        assert_eq!(Kind::from_index(Kind::Lattice.index()), Kind::Lattice);
    }
}

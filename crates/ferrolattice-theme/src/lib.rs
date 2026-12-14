//! Color schemes for Ferrolattice.
//!
//! A *scheme* (Rust/copper, petrol, ...) is a TOML file in `schemes/` with a
//! `[light]` and a `[dark]` palette. The built-in schemes are embedded at
//! compile time ([`builtin`]); the same format can be loaded from disk with
//! [`Scheme::parse`], so the community can contribute more.
//!
//! The crate has no UI dependency: the app copies the resolved [`Palette`]
//! into the Slint `Theme` global.
//!
//! # File format
//!
//! ```toml
//! id = "rust"              # unique, lowercase ASCII, used in settings
//! name = "Rust & Copper"   # display name
//!
//! [light]                  # and the same keys again in [dark]
//! background = "#F6EFEA"   # every color is "#RRGGBB"
//! # ... see `Palette` for all keys
//! ```

mod custom;

pub use custom::{CUSTOM_SCHEME_ID, CustomScheme};

use std::sync::OnceLock;

use serde::Deserialize;

/// Embedded `(file name, content)` of the built-in schemes, in display order.
const BUILTIN_SOURCES: [(&str, &str); 6] = [
    ("rust.toml", include_str!("../schemes/rust.toml")),
    ("petrol.toml", include_str!("../schemes/petrol.toml")),
    ("violet.toml", include_str!("../schemes/violet.toml")),
    ("blue.toml", include_str!("../schemes/blue.toml")),
    ("forest.toml", include_str!("../schemes/forest.toml")),
    ("graphite.toml", include_str!("../schemes/graphite.toml")),
];

/// Id of the scheme used when nothing else is chosen.
pub const DEFAULT_SCHEME_ID: &str = "rust";

/// Errors while reading a scheme file.
#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    /// The file is not valid TOML or keys are missing/unknown.
    #[error("invalid scheme file: {0}")]
    Toml(#[from] toml::de::Error),
    /// A color is not written as `#RRGGBB`.
    #[error("invalid color {0:?}, expected \"#RRGGBB\"")]
    Color(String),
    /// The id is empty or contains characters other than `a-z`, `0-9`, `-`.
    #[error("invalid scheme id {0:?}")]
    Id(String),
}

/// An opaque sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// Parses `#RRGGBB`.
    ///
    /// # Errors
    /// Returns [`ThemeError::Color`] for any other input.
    pub fn parse(text: &str) -> Result<Self, ThemeError> {
        let bad = || ThemeError::Color(text.to_owned());
        let hex = text.strip_prefix('#').ok_or_else(bad)?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| bad());
        Ok(Self {
            r: channel(0)?,
            g: channel(2)?,
            b: channel(4)?,
        })
    }

    /// WCAG relative luminance (0.0 black .. 1.0 white).
    #[must_use]
    pub fn luminance(self) -> f64 {
        let lin = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// WCAG contrast ratio between two colors (1.0 .. 21.0).
    #[must_use]
    pub fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

/// Raw palette as written in the TOML file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPalette {
    background: String,
    surface: String,
    sidebar: String,
    bubble_outgoing: String,
    bubble_incoming: String,
    text_primary: String,
    text_secondary: String,
    accent: String,
    accent_text: String,
    divider: String,
    unread_badge: String,
    chat_wallpaper_pattern: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScheme {
    id: String,
    name: String,
    light: RawPalette,
    dark: RawPalette,
}

/// The semantic color tokens of one light or dark variant.
///
/// Keys in the TOML files use `snake_case` (`bubble_outgoing`); the Slint
/// `Theme` global uses the same names in `kebab-case`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Chat area background (under the wallpaper pattern).
    pub background: Rgb,
    /// Cards, dialogs, input fields.
    pub surface: Rgb,
    /// Chat list column.
    pub sidebar: Rgb,
    /// Own messages.
    pub bubble_outgoing: Rgb,
    /// Messages from others.
    pub bubble_incoming: Rgb,
    /// Main text, also used inside bubbles.
    pub text_primary: Rgb,
    /// Timestamps, previews, hints.
    pub text_secondary: Rgb,
    /// Buttons, links, selection.
    pub accent: Rgb,
    /// Text/icons on top of `accent`.
    pub accent_text: Rgb,
    /// Thin separator lines.
    pub divider: Rgb,
    /// Unread counter background (text on it is `accent_text`).
    pub unread_badge: Rgb,
    /// Line color of the lattice pattern in the chat area.
    pub chat_wallpaper_pattern: Rgb,
}

impl Palette {
    fn from_raw(raw: &RawPalette) -> Result<Self, ThemeError> {
        Ok(Self {
            background: Rgb::parse(&raw.background)?,
            surface: Rgb::parse(&raw.surface)?,
            sidebar: Rgb::parse(&raw.sidebar)?,
            bubble_outgoing: Rgb::parse(&raw.bubble_outgoing)?,
            bubble_incoming: Rgb::parse(&raw.bubble_incoming)?,
            text_primary: Rgb::parse(&raw.text_primary)?,
            text_secondary: Rgb::parse(&raw.text_secondary)?,
            accent: Rgb::parse(&raw.accent)?,
            accent_text: Rgb::parse(&raw.accent_text)?,
            divider: Rgb::parse(&raw.divider)?,
            unread_badge: Rgb::parse(&raw.unread_badge)?,
            chat_wallpaper_pattern: Rgb::parse(&raw.chat_wallpaper_pattern)?,
        })
    }

    /// Color for the outline of input fields, secondary buttons and other
    /// controls: the softest tone between the background and `text_secondary`
    /// that still reaches 3:1 (WCAG 1.4.11) on every background.
    #[must_use]
    pub fn control_border(&self) -> Rgb {
        let from = self.surface;
        let to = self.text_secondary;
        let mut best = to;
        for step in 0..=50u8 {
            let t = f64::from(step) / 50.0;
            // Rounded to the nearest 8-bit channel value.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let mix =
                |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as u8;
            let c = Rgb {
                r: mix(from.r, to.r),
                g: mix(from.g, to.g),
                b: mix(from.b, to.b),
            };
            if self
                .text_backgrounds()
                .iter()
                .all(|(_, bg)| c.contrast(*bg) >= 3.05)
            {
                best = c;
                break;
            }
        }
        best
    }

    /// Backgrounds on which `text_primary` and `text_secondary` must stay
    /// readable (WCAG AA, 4.5:1).
    #[must_use]
    pub fn text_backgrounds(&self) -> [(&'static str, Rgb); 5] {
        [
            ("background", self.background),
            ("surface", self.surface),
            ("sidebar", self.sidebar),
            ("bubble_outgoing", self.bubble_outgoing),
            ("bubble_incoming", self.bubble_incoming),
        ]
    }
}

/// A color scheme with a light and a dark variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scheme {
    /// Unique id (`rust`, `petrol`, ...).
    pub id: String,
    /// Display name (not translated; it is a proper name).
    pub name: String,
    /// Light variant.
    pub light: Palette,
    /// Dark variant.
    pub dark: Palette,
}

impl Scheme {
    /// Parses and validates a scheme file.
    ///
    /// # Errors
    /// Returns a [`ThemeError`] for invalid TOML, missing or unknown keys,
    /// malformed colors or an invalid id.
    pub fn parse(source: &str) -> Result<Self, ThemeError> {
        let raw: RawScheme = toml::from_str(source)?;
        let id_ok = !raw.id.is_empty()
            && raw
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok {
            return Err(ThemeError::Id(raw.id));
        }
        Ok(Self {
            light: Palette::from_raw(&raw.light)?,
            dark: Palette::from_raw(&raw.dark)?,
            id: raw.id,
            name: raw.name,
        })
    }

    /// The palette for light or dark mode.
    #[must_use]
    pub fn palette(&self, dark: bool) -> &Palette {
        if dark { &self.dark } else { &self.light }
    }
}

/// The built-in schemes, parsed once.
///
/// # Panics
/// Never in a released build: a unit test checks that all embedded files
/// parse. A broken file is a programming error, not a runtime condition.
#[must_use]
pub fn builtin() -> &'static [Scheme] {
    static SCHEMES: OnceLock<Vec<Scheme>> = OnceLock::new();
    SCHEMES.get_or_init(|| {
        BUILTIN_SOURCES
            .iter()
            .map(|(file, src)| {
                Scheme::parse(src).unwrap_or_else(|e| panic!("built-in scheme {file}: {e}"))
            })
            .collect()
    })
}

/// Finds a built-in scheme by id; falls back to the first one.
#[must_use]
pub fn builtin_by_id(id: &str) -> &'static Scheme {
    let all = builtin();
    all.iter().find(|s| s.id == id).unwrap_or(&all[0])
}

/// User choice for light/dark.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Follow the operating system (default).
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl Mode {
    /// Whether dark colors are used, given what the system currently reports.
    #[must_use]
    pub fn is_dark(self, system_is_dark: bool) -> bool {
        match self {
            Self::System => system_is_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    /// Index used by the UI selector (0 System, 1 Light, 2 Dark).
    #[must_use]
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }
}

/// Asks the OS whether it uses a dark theme (Windows registry, XDG portal).
/// Falls back to light if it cannot be determined.
#[must_use]
#[cfg(not(target_os = "android"))]
pub fn system_is_dark() -> bool {
    matches!(dark_light::detect(), Ok(dark_light::Mode::Dark))
}

/// SVG path commands for the chat wallpaper: a rhombic lattice (two families
/// of 45 degree lines `pitch` apart) with a small diamond node at every
/// third crossing, covering `width` x `height` pixels. Meant for a single
/// Slint `Path` with a matching viewbox; the caller clips it.
#[must_use]
#[allow(clippy::many_single_char_names)]
pub fn lattice_path(width: u32, height: u32, pitch: u32) -> String {
    use std::fmt::Write as _;

    let (w, h, p) = (i64::from(width), i64::from(height), i64::from(pitch.max(8)));
    let mut out = String::new();
    // Lines x - y = k*p and x + y = k*p, clipped to the rectangle. Where a
    // line crosses an edge, the coordinate is an integer because slope is 1.
    for k in (-h / p - 1)..=(w / p + 1) {
        let c = k * p;
        // x = y + c, y in [max(0,-c), min(h, w-c)]
        let (y0, y1) = (0.max(-c), h.min(w - c));
        if y0 < y1 {
            let _ = write!(out, "M {} {} L {} {} ", y0 + c, y0, y1 + c, y1);
        }
    }
    for k in 0..=((w + h) / p + 1) {
        let c = k * p;
        // x = c - y, y in [max(0,c-w), min(h,c)]
        let (y0, y1) = (0.max(c - w), h.min(c));
        if y0 < y1 {
            let _ = write!(out, "M {} {} L {} {} ", c - y0, y0, c - y1, y1);
        }
    }
    // Nodes: crossings of x - y = a*p and x + y = b*p are at
    // x = (a+b)*p/2, y = (b-a)*p/2 (needs a+b even for integer pixels).
    let r = (p / 8).max(2);
    for a in (-h / p - 1)..=(w / p + 1) {
        for b in 0..=((w + h) / p + 1) {
            if (a + b) % 2 != 0 || (a + b).rem_euclid(6) != 0 {
                continue;
            }
            let (x, y) = ((a + b) * p / 2, (b - a) * p / 2);
            if x - r < 0 || y - r < 0 || x + r > w || y + r > h {
                continue;
            }
            let _ = write!(
                out,
                "M {} {} L {} {} L {} {} L {} {} Z ",
                x,
                y - r,
                x + r,
                y,
                x,
                y + r,
                x - r,
                y
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_schemes_parse() {
        assert_eq!(builtin().len(), 6);
        let mut ids: Vec<_> = builtin().iter().map(|s| s.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 6, "ids must be unique");
        assert!(builtin().iter().any(|s| s.id == DEFAULT_SCHEME_ID));
    }

    #[test]
    fn missing_token_is_rejected() {
        let src = include_str!("../schemes/rust.toml").replace("divider = ", "dividr = ");
        assert!(Scheme::parse(&src).is_err());
    }

    #[test]
    fn bad_color_and_id_are_rejected() {
        let src = include_str!("../schemes/rust.toml").replace("#F6EFEA", "red");
        assert!(matches!(Scheme::parse(&src), Err(ThemeError::Color(_))));
        let src = include_str!("../schemes/rust.toml").replace("id = \"rust\"", "id = \"Ru st\"");
        assert!(matches!(Scheme::parse(&src), Err(ThemeError::Id(_))));
    }

    #[test]
    fn color_parsing() {
        assert_eq!(
            Rgb::parse("#0a1B2c").ok(),
            Some(Rgb {
                r: 10,
                g: 27,
                b: 44
            })
        );
        assert!(Rgb::parse("#fff").is_err());
        assert!(Rgb::parse("0a1b2c").is_err());
        assert!(Rgb::parse("#gg0000").is_err());
    }

    #[test]
    fn contrast_reference_values() {
        let black = Rgb { r: 0, g: 0, b: 0 };
        let white = Rgb {
            r: 255,
            g: 255,
            b: 255,
        };
        assert!((black.contrast(white) - 21.0).abs() < 0.01);
        assert!((white.contrast(white) - 1.0).abs() < 0.01);
    }

    #[test]
    fn lattice_path_is_nonempty_and_in_bounds() {
        let path = lattice_path(400, 300, 40);
        assert!(path.starts_with('M'));
        let nums: Vec<i64> = path
            .split_whitespace()
            .filter_map(|t| t.parse().ok())
            .collect();
        assert!(nums.len().is_multiple_of(2));
        assert!(
            nums.chunks(2)
                .all(|xy| (0..=400).contains(&xy[0]) && (0..=300).contains(&xy[1]))
        );
    }

    #[test]
    fn mode_resolution() {
        assert!(Mode::System.is_dark(true));
        assert!(!Mode::System.is_dark(false));
        assert!(!Mode::Light.is_dark(true));
        assert!(Mode::Dark.is_dark(false));
        assert_eq!(Mode::from_index(2), Mode::Dark);
        assert_eq!(Mode::from_index(9), Mode::System);
    }

    /// WCAG AA: 4.5:1 for text on every surface it appears on, and for
    /// `accent_text` on `accent` / `unread_badge`.
    #[test]
    fn text_contrast_meets_wcag_aa() {
        let mut failures = Vec::new();
        for scheme in builtin() {
            for dark in [false, true] {
                let p = scheme.palette(dark);
                let mut check = |what: String, a: Rgb, b: Rgb| {
                    let ratio = a.contrast(b);
                    if ratio < 4.5 {
                        failures.push(format!(
                            "{} {} {what}: {ratio:.2}",
                            scheme.id,
                            if dark { "dark" } else { "light" }
                        ));
                    }
                };
                for (name, bg) in p.text_backgrounds() {
                    check(format!("text_primary on {name}"), p.text_primary, bg);
                    check(format!("text_secondary on {name}"), p.text_secondary, bg);
                }
                check("accent_text on accent".into(), p.accent_text, p.accent);
                check(
                    "accent_text on unread_badge".into(),
                    p.accent_text,
                    p.unread_badge,
                );
            }
        }
        assert!(
            failures.is_empty(),
            "contrast failures:\n{}",
            failures.join("\n")
        );
    }

    /// WCAG AA for the rest of the interface: the accent is used as text
    /// (links, names, counters) and as focus ring, so it needs 4.5:1 on every
    /// surface; the control outline needs 3:1 (non-text contrast), and
    /// secondary text must stay readable on hover backgrounds (`divider`).
    #[test]
    fn accent_text_and_component_contrast_meet_wcag_aa() {
        let mut failures = Vec::new();
        for scheme in builtin() {
            for dark in [false, true] {
                let p = scheme.palette(dark);
                let tag = format!("{} {}", scheme.id, if dark { "dark" } else { "light" });
                for (name, bg) in p.text_backgrounds() {
                    let r = p.accent.contrast(bg);
                    if r < 4.5 {
                        failures.push(format!("{tag} accent on {name}: {r:.2}"));
                    }
                    let r = p.control_border().contrast(bg);
                    if r < 3.0 {
                        failures.push(format!("{tag} control_border on {name}: {r:.2}"));
                    }
                }
                for (what, c) in [
                    ("text_primary", p.text_primary),
                    ("text_secondary", p.text_secondary),
                ] {
                    let r = c.contrast(p.divider);
                    if r < 4.5 {
                        failures.push(format!("{tag} {what} on divider: {r:.2}"));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "contrast failures:\n{}",
            failures.join("\n")
        );
    }
}

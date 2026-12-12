//! A color scheme derived from one accent color (and optional overrides).
//!
//! The user picks an accent; every other token is derived from its hue and
//! saturation. Optional overrides replace the bubble colors and the chat
//! background. Whatever is chosen, the result is nudged until text stays
//! readable (WCAG AA, 4.5:1) and the accent is visible against the
//! background (3:1); chosen colors that cannot be used as they are move
//! towards lighter or darker, never the text.

#![allow(clippy::many_single_char_names)]

use crate::{Palette, Rgb, Scheme};

/// Id of the scheme returned by [`CustomScheme::to_scheme`].
pub const CUSTOM_SCHEME_ID: &str = "custom";

/// Minimum contrast for text.
const TEXT_CONTRAST: f64 = 4.5;
/// Minimum contrast of the accent against every surface: it is used as text
/// (links, names, counters) as well as for the focus ring.
const ACCENT_CONTRAST: f64 = 4.5;

/// What the user chose: an accent plus optional overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomScheme {
    /// Main color for buttons, links and selection.
    pub accent: Rgb,
    /// Own message bubbles (derived from the accent if `None`).
    pub bubble_outgoing: Option<Rgb>,
    /// Bubbles of others (derived if `None`).
    pub bubble_incoming: Option<Rgb>,
    /// Chat background (derived if `None`).
    pub background: Option<Rgb>,
}

impl Default for CustomScheme {
    fn default() -> Self {
        Self {
            accent: Rgb {
                r: 0xB5,
                g: 0x53,
                b: 0x2A,
            },
            bubble_outgoing: None,
            bubble_incoming: None,
            background: None,
        }
    }
}

/// Hue (degrees), saturation and lightness (both 0..1).
#[derive(Debug, Clone, Copy)]
struct Hsl {
    h: f64,
    s: f64,
    l: f64,
}

impl Hsl {
    fn of(c: Rgb) -> Self {
        let (r, g, b) = (
            f64::from(c.r) / 255.0,
            f64::from(c.g) / 255.0,
            f64::from(c.b) / 255.0,
        );
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = f64::midpoint(max, min);
        let d = max - min;
        if d < 1e-9 {
            return Self { h: 0.0, s: 0.0, l };
        }
        let s = d / (1.0 - (2.0 * l - 1.0).abs());
        let h = if (max - r).abs() < 1e-9 {
            ((g - b) / d).rem_euclid(6.0)
        } else if (max - g).abs() < 1e-9 {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        Self {
            h: h * 60.0,
            s: s.clamp(0.0, 1.0),
            l,
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn rgb(self) -> Rgb {
        let s = self.s.clamp(0.0, 1.0);
        let l = self.l.clamp(0.0, 1.0);
        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
        let hp = self.h.rem_euclid(360.0) / 60.0;
        let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
        let (r, g, b) = match hp {
            h if h < 1.0 => (c, x, 0.0),
            h if h < 2.0 => (x, c, 0.0),
            h if h < 3.0 => (0.0, c, x),
            h if h < 4.0 => (0.0, x, c),
            h if h < 5.0 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = l - c / 2.0;
        let byte = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
        Rgb {
            r: byte(r),
            g: byte(g),
            b: byte(b),
        }
    }

    fn with(self, s: f64, l: f64) -> Rgb {
        Self { s, l, ..self }.rgb()
    }
}

/// Moves `color` in steps of 1% lightness (lighter in light mode, darker in
/// dark mode) until `ok` holds, at most to white/black.
fn nudge(color: Rgb, dark: bool, ok: impl Fn(Rgb) -> bool) -> Rgb {
    let mut hsl = Hsl::of(color);
    let mut current = color;
    for _ in 0..100 {
        if ok(current) {
            break;
        }
        hsl.l = (hsl.l + if dark { -0.01 } else { 0.01 }).clamp(0.0, 1.0);
        current = hsl.rgb();
    }
    current
}

/// Makes `color` readable behind both text colors.
fn fit_background(color: Rgb, dark: bool, texts: [Rgb; 2]) -> Rgb {
    nudge(color, dark, |c| {
        texts.iter().all(|t| t.contrast(c) >= TEXT_CONTRAST)
    })
}

impl CustomScheme {
    /// The palette for light or dark mode.
    #[must_use]
    pub fn palette(&self, dark: bool) -> Palette {
        let base = Hsl::of(self.accent);
        let hue = base.h;
        // Greys stay grey; saturated accents give a gentle tint.
        let tint = (base.s * 0.5).clamp(0.0, 0.35).min(base.s);
        let hsl = |s: f64, l: f64| Hsl { h: hue, s, l };

        let (text_primary, text_secondary) = if dark {
            (hsl(tint, 0.93).rgb(), hsl(tint * 0.6, 0.72).rgb())
        } else {
            (hsl(tint, 0.12).rgb(), hsl(tint * 0.6, 0.34).rgb())
        };
        let texts = [text_primary, text_secondary];
        let fit = |c: Rgb| fit_background(c, dark, texts);

        // Chat background, then the surfaces derived from it.
        let background = fit(self.background.unwrap_or_else(|| {
            if dark {
                hsl(tint * 0.7, 0.09).rgb()
            } else {
                hsl(tint, 0.94).rgb()
            }
        }));
        let bg = Hsl::of(background);
        let shifted = |dl: f64| fit(Hsl { l: bg.l + dl, ..bg }.rgb());
        let (surface, sidebar, divider) = if dark {
            (shifted(0.03), shifted(0.015), shifted(0.11))
        } else {
            (shifted(0.05), shifted(0.03), shifted(-0.07))
        };
        // Text sits on dividers (hover backgrounds), so they must stay readable
        // too. If the background is at the limit, go the other way.
        let divider = if divider == background {
            fit(Hsl {
                l: bg.l + if dark { -0.11 } else { 0.07 },
                ..bg
            }
            .rgb())
        } else {
            divider
        };

        let bubble_outgoing = fit(self.bubble_outgoing.unwrap_or_else(|| {
            if dark {
                hsl((base.s * 0.6).clamp(0.2, 0.6), 0.22).rgb()
            } else {
                hsl((base.s * 0.8).clamp(0.25, 0.7), 0.85).rgb()
            }
        }));
        let bubble_incoming =
            fit(self
                .bubble_incoming
                .unwrap_or(if dark { hsl(tint, 0.16).rgb() } else { surface }));

        // Accent: visible against the background; text on it is white or
        // near-black, whichever reads better (one of them always reaches 4.5).
        let surfaces = [
            background,
            surface,
            sidebar,
            bubble_outgoing,
            bubble_incoming,
        ];
        let accent = nudge(Hsl::of(self.accent).rgb(), !dark, |c| {
            surfaces.iter().all(|s| c.contrast(*s) >= ACCENT_CONTRAST)
        });
        let white = Rgb {
            r: 255,
            g: 255,
            b: 255,
        };
        let ink = Hsl::of(accent).with(0.5, 0.06);
        let accent_text = if accent.contrast(white) >= accent.contrast(ink) {
            white
        } else {
            ink
        };
        let accent_text = if accent_text.contrast(accent) >= TEXT_CONTRAST {
            accent_text
        } else if accent.contrast(white) >= accent.contrast(Rgb { r: 0, g: 0, b: 0 }) {
            white
        } else {
            Rgb { r: 0, g: 0, b: 0 }
        };

        let pattern = Hsl {
            l: bg.l + if dark { 0.05 } else { -0.05 },
            ..bg
        }
        .rgb();
        Palette {
            background,
            surface,
            sidebar,
            bubble_outgoing,
            bubble_incoming,
            text_primary,
            text_secondary,
            accent,
            accent_text,
            divider,
            unread_badge: accent,
            chat_wallpaper_pattern: pattern,
        }
    }

    /// Both variants as a [`Scheme`] with id [`CUSTOM_SCHEME_ID`].
    #[must_use]
    pub fn to_scheme(&self) -> Scheme {
        Scheme {
            id: CUSTOM_SCHEME_ID.to_owned(),
            name: "Custom".to_owned(),
            light: self.palette(false),
            dark: self.palette(true),
        }
    }
}

impl Rgb {
    /// `#RRGGBB` in upper case.
    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(spec: &CustomScheme, what: &str) {
        for dark in [false, true] {
            let p = spec.palette(dark);
            let tag = format!("{what} dark={dark}");
            for (name, bg) in p.text_backgrounds() {
                assert!(
                    p.text_primary.contrast(bg) >= TEXT_CONTRAST,
                    "{tag}: primary on {name}"
                );
                assert!(
                    p.text_secondary.contrast(bg) >= TEXT_CONTRAST,
                    "{tag}: secondary on {name}"
                );
            }
            assert!(
                p.accent_text.contrast(p.accent) >= TEXT_CONTRAST,
                "{tag}: accent text"
            );
            for (name, bg) in p.text_backgrounds() {
                assert!(
                    p.accent.contrast(bg) >= ACCENT_CONTRAST,
                    "{tag}: accent on {name}"
                );
                assert!(
                    p.control_border().contrast(bg) >= 3.0,
                    "{tag}: border on {name}"
                );
            }
            for c in [p.text_primary, p.text_secondary] {
                assert!(c.contrast(p.divider) >= TEXT_CONTRAST, "{tag}: divider");
            }
        }
    }

    fn rgb(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }

    #[test]
    fn contrast_holds_for_many_accents() {
        for h in (0..360).step_by(15) {
            for (s, l) in [(1.0, 0.5), (0.9, 0.2), (0.9, 0.9), (0.3, 0.5), (0.0, 0.5)] {
                let accent = Hsl {
                    h: f64::from(h),
                    s,
                    l,
                }
                .rgb();
                let spec = CustomScheme {
                    accent,
                    ..CustomScheme::default()
                };
                check(&spec, &accent.to_hex());
            }
        }
    }

    #[test]
    fn contrast_holds_with_extreme_overrides() {
        let extremes = [
            rgb(0, 0, 0),
            rgb(255, 255, 255),
            rgb(128, 128, 128),
            rgb(255, 0, 0),
        ];
        for a in extremes {
            for b in extremes {
                let spec = CustomScheme {
                    accent: rgb(0x20, 0x90, 0xE0),
                    bubble_outgoing: Some(a),
                    bubble_incoming: Some(b),
                    background: Some(a),
                };
                check(&spec, &format!("{} {}", a.to_hex(), b.to_hex()));
            }
        }
    }

    #[test]
    fn overrides_are_kept_when_readable() {
        let spec = CustomScheme {
            accent: rgb(0x2E, 0x7D, 0x32),
            bubble_outgoing: Some(rgb(0xDC, 0xF8, 0xC6)),
            bubble_incoming: None,
            background: Some(rgb(0xF0, 0xF4, 0xF8)),
        };
        let p = spec.palette(false);
        assert_eq!(p.bubble_outgoing, rgb(0xDC, 0xF8, 0xC6));
        assert_eq!(p.background, rgb(0xF0, 0xF4, 0xF8));
    }

    #[test]
    fn hsl_round_trip_and_hex() {
        for c in [
            rgb(181, 83, 42),
            rgb(0, 0, 0),
            rgb(255, 255, 255),
            rgb(12, 200, 99),
        ] {
            assert_eq!(Hsl::of(c).rgb(), c);
        }
        assert_eq!(rgb(10, 27, 44).to_hex(), "#0A1B2C");
        assert_eq!(
            Rgb::parse(&rgb(10, 27, 44).to_hex()).ok(),
            Some(rgb(10, 27, 44))
        );
    }

    #[test]
    fn scheme_has_custom_id() {
        let s = CustomScheme::default().to_scheme();
        assert_eq!(s.id, CUSTOM_SCHEME_ID);
        assert_ne!(s.light, s.dark);
    }
}

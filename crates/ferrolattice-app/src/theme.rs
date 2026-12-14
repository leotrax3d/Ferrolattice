//! Applies a color scheme from `ferrolattice-theme` to the Slint `Theme`
//! global, keeps it in sync with the system light/dark setting and the
//! window scale factor, and handles the appearance controls (presets, custom
//! colors, chat background).

use std::{cell::RefCell, rc::Rc, time::Duration};

#[cfg(target_os = "android")]
use crate::system_is_dark;
#[cfg(not(target_os = "android"))]
use ferrolattice_theme::system_is_dark;
use ferrolattice_theme::{CustomScheme, Mode, Palette, Rgb};
use slint::{ComponentHandle as _, ModelRc, SharedString, VecModel};

use crate::{
    Appearance, ChatPalette, MainWindow, Setup, Swatch, Theme,
    settings::{CustomColors, Store},
    wallpaper::{self, Kind},
};

/// Tick of the background check (system dark mode, window scale factor).
const POLL: Duration = Duration::from_secs(1);
/// System dark mode is re-read every this many ticks.
const SYSTEM_EVERY: u32 = 5;
/// Delay before appearance changes are written to the preferences file.
const SAVE_DELAY: Duration = Duration::from_millis(400);

struct State {
    /// Index into the built-in schemes, or `None` for the custom scheme.
    scheme_index: Option<usize>,
    custom: CustomScheme,
    mode: Mode,
    system_dark: bool,
    kind: Kind,
    strength: f32,
    scale: f32,
}

fn color(c: Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(c.r, c.g, c.b)
}

fn rgb(c: slint::Color) -> Rgb {
    Rgb {
        r: c.red(),
        g: c.green(),
        b: c.blue(),
    }
}

fn swatch(name: &str, c: Rgb) -> Swatch {
    Swatch {
        name: name.into(),
        color: color(c),
        hex: c.to_hex().into(),
    }
}

/// Linear mix of two colors (`t` = 0 gives `a`).
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let channel = |a: u8, b: u8| {
        let value = f32::from(a) + (f32::from(b) - f32::from(a)) * t;
        // Rounded and clamped, so the cast cannot truncate.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = value.round().clamp(0.0, 255.0) as u8;
        byte
    };
    Rgb {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
    }
}

fn palette_of(state: &State, dark: bool) -> Palette {
    match state.scheme_index {
        Some(i) => {
            let schemes = ferrolattice_theme::builtin();
            *schemes[i.min(schemes.len() - 1)].palette(dark)
        }
        None => state.custom.palette(dark),
    }
}

fn apply_palette(window: &MainWindow, state: &State, p: &Palette) {
    let theme = window.global::<Theme>();
    theme.set_background(color(p.background));
    theme.set_surface(color(p.surface));
    theme.set_sidebar(color(p.sidebar));
    theme.set_bubble_outgoing(color(p.bubble_outgoing));
    theme.set_bubble_incoming(color(p.bubble_incoming));
    theme.set_text_primary(color(p.text_primary));
    theme.set_text_secondary(color(p.text_secondary));
    theme.set_accent(color(p.accent));
    theme.set_accent_text(color(p.accent_text));
    theme.set_divider(color(p.divider));
    theme.set_control_border(color(p.control_border()));
    theme.set_unread_badge(color(p.unread_badge));
    theme.set_chat_wallpaper_pattern(color(p.chat_wallpaper_pattern));

    theme.set_chat_wallpaper_kind(state.kind.index());
    theme.set_chat_wallpaper_strength(state.strength);
    let (ink, opacity) =
        wallpaper::pattern_color(p.chat_wallpaper_pattern, p.text_secondary, state.strength);
    if let Some(tile) = wallpaper::tile(state.kind, ink, opacity, state.scale) {
        theme.set_chat_wallpaper_tile(tile.image);
        theme.set_chat_wallpaper_tile_width(tile.width);
        theme.set_chat_wallpaper_tile_height(tile.height);
    }
    let blend = 0.10 + 0.30 * state.strength;
    theme.set_chat_gradient_top(color(mix(p.background, p.surface, 0.5)));
    theme.set_chat_gradient_bottom(color(mix(p.background, p.accent, blend)));

    let swatches = [
        swatch("background", p.background),
        swatch("surface", p.surface),
        swatch("sidebar", p.sidebar),
        swatch("bubble-outgoing", p.bubble_outgoing),
        swatch("bubble-incoming", p.bubble_incoming),
        swatch("text-primary", p.text_primary),
        swatch("text-secondary", p.text_secondary),
        swatch("accent", p.accent),
        swatch("accent-text", p.accent_text),
        swatch("divider", p.divider),
        swatch("unread-badge", p.unread_badge),
        swatch("chat-wallpaper-pattern", p.chat_wallpaper_pattern),
    ];
    theme.set_swatches(ModelRc::new(VecModel::from(swatches.to_vec())));
}

fn apply(window: &MainWindow, state: &State) {
    let schemes = ferrolattice_theme::builtin();
    let dark = state.mode.is_dark(state.system_dark);
    apply_palette(window, state, &palette_of(state, dark));
    let theme = window.global::<Theme>();
    theme.set_dark(dark);
    let previews: Vec<ChatPalette> = schemes
        .iter()
        .map(|scheme| {
            let p = scheme.palette(dark);
            ChatPalette {
                scheme_id: scheme.id.as_str().into(),
                accent: color(p.accent),
                background: color(p.background),
                incoming: color(p.bubble_incoming),
                outgoing: color(p.bubble_outgoing),
                text_color: color(p.text_primary),
            }
        })
        .collect();
    theme.set_chat_palettes(ModelRc::new(VecModel::from(previews)));
    // The custom scheme has the index after the last preset.
    let index = state.scheme_index.unwrap_or(schemes.len());
    theme.set_scheme_index(i32::try_from(index).unwrap_or(0));
    theme.set_mode_index(match state.mode {
        Mode::System => 0,
        Mode::Light => 1,
        Mode::Dark => 2,
    });
    let previews: Vec<ChatPalette> = schemes
        .iter()
        .map(|scheme| {
            let p = scheme.palette(dark);
            ChatPalette {
                scheme_id: scheme.id.as_str().into(),
                accent: color(p.accent),
                background: color(p.background),
                incoming: color(p.bubble_incoming),
                outgoing: color(p.bubble_outgoing),
                text_color: color(p.text_primary),
            }
        })
        .collect();
    theme.set_chat_palettes(ModelRc::new(VecModel::from(previews)));
    // The custom scheme has the index after the last preset.
    let index = state.scheme_index.unwrap_or(schemes.len());
    theme.set_scheme_index(i32::try_from(index).unwrap_or(0));
    theme.set_mode_index(match state.mode {
        Mode::System => 0,
        Mode::Light => 1,
        Mode::Dark => 2,
    });
    let appearance = window.global::<Appearance>();
    appearance.set_has_outgoing(state.custom.bubble_outgoing.is_some());
    appearance.set_has_incoming(state.custom.bubble_incoming.is_some());
    appearance.set_has_background(state.custom.background.is_some());
}

fn custom_prefs(custom: &CustomScheme) -> CustomColors {
    CustomColors {
        accent: custom.accent.to_hex(),
        bubble_outgoing: custom.bubble_outgoing.map(Rgb::to_hex),
        bubble_incoming: custom.bubble_incoming.map(Rgb::to_hex),
        background: custom.background.map(Rgb::to_hex),
    }
}

/// Stores the appearance choices (not while the theme demo is shown).
fn save(window: &MainWindow, store: &RefCell<Store>, state: &State) {
    if window.get_show_theme_demo() {
        return;
    }
    let mut store = store.borrow_mut();
    let schemes = ferrolattice_theme::builtin();
    store.preferences.scheme = match state.scheme_index {
        Some(i) => schemes[i.min(schemes.len() - 1)].id.clone(),
        None => ferrolattice_theme::CUSTOM_SCHEME_ID.to_owned(),
    };
    store.preferences.mode = window.global::<Theme>().get_mode_index();
    store.preferences.custom = custom_prefs(&state.custom);
    store.preferences.wallpaper = state.kind.index();
    store.preferences.wallpaper_strength = state.strength;
    store.save(&window.global::<Setup>());
}

fn window_scale(window: &MainWindow) -> f32 {
    window.window().scale_factor().clamp(1.0, 4.0).ceil()
}

type Shared = Rc<RefCell<State>>;

/// What the callbacks share. Changes apply at once; storing them is delayed a
/// little so dragging a slider does not write the file on every step.
#[derive(Clone)]
struct Ctx {
    window: slint::Weak<MainWindow>,
    state: Shared,
    store: Rc<RefCell<Store>>,
    save_timer: Rc<slint::Timer>,
}

impl Ctx {
    fn update(&self, change: impl FnOnce(&mut State)) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        {
            let mut st = self.state.borrow_mut();
            change(&mut st);
            apply(&w, &st);
        }
        let ctx = self.clone();
        self.save_timer
            .start(slint::TimerMode::SingleShot, SAVE_DELAY, move || {
                if let Some(w) = ctx.window.upgrade() {
                    save(&w, &ctx.store, &ctx.state.borrow());
                }
            });
    }
}

/// Makes the custom scheme the active one, starting from the colors of the
/// preset that was active so far.
fn switch_to_custom(st: &mut State) {
    if st.scheme_index.is_some() {
        let dark = st.mode.is_dark(st.system_dark);
        st.custom = CustomScheme {
            accent: palette_of(st, dark).accent,
            ..CustomScheme::default()
        };
        st.scheme_index = None;
    }
}

/// Sets up the theme: initial scheme, callbacks for switching at runtime and
/// polling of the system setting and window scale. The returned timer must
/// stay alive as long as the window.
#[allow(clippy::too_many_lines)]
pub fn init(window: &MainWindow, preferences: Rc<RefCell<Store>>) -> slint::Timer {
    let schemes = ferrolattice_theme::builtin();
    let names: Vec<SharedString> = schemes.iter().map(|s| s.name.as_str().into()).collect();
    window
        .global::<Theme>()
        .set_scheme_names(ModelRc::new(VecModel::from(names)));

    let default_index = schemes
        .iter()
        .position(|s| s.id == ferrolattice_theme::DEFAULT_SCHEME_ID)
        .unwrap_or(0);
    let state = {
        let preferences = preferences.borrow();
        let prefs = &preferences.preferences;
        let custom_chosen = prefs.scheme == ferrolattice_theme::CUSTOM_SCHEME_ID;
        Rc::new(RefCell::new(State {
            scheme_index: if custom_chosen {
                None
            } else {
                Some(
                    schemes
                        .iter()
                        .position(|scheme| scheme.id == prefs.scheme)
                        .unwrap_or(default_index),
                )
            },
            custom: prefs.custom.to_scheme(),
            mode: Mode::from_index(prefs.mode),
            system_dark: system_is_dark(),
            kind: Kind::from_index(prefs.wallpaper),
            strength: prefs.wallpaper_strength.clamp(0.0, 1.0),
            scale: window_scale(window),
        }))
    };
    apply(window, &state.borrow());

    let appearance = window.global::<Appearance>();
    let preset_count = schemes.len();
    let ctx = Ctx {
        window: window.as_weak(),
        state: Rc::clone(&state),
        store: preferences,
        save_timer: Rc::new(slint::Timer::default()),
    };

    // Preset chosen (index == preset count selects the custom scheme).
    let c = ctx.clone();
    let select = Rc::new(move |i: i32| {
        c.update(|st| {
            let i = usize::try_from(i).unwrap_or(0);
            if i >= preset_count {
                switch_to_custom(st);
            } else {
                st.scheme_index = Some(i);
            }
        });
    });
    let s = Rc::clone(&select);
    appearance.on_scheme_selected(move |i| s(i));
    window.on_scheme_selected(move |i| select(i));

    let c = ctx.clone();
    let mode = Rc::new(move |i: i32| {
        c.update(|st| {
            st.mode = Mode::from_index(i);
            st.system_dark = system_is_dark();
        });
    });
    let m = Rc::clone(&mode);
    appearance.on_mode_selected(move |i| m(i));
    window.on_mode_selected(move |i| mode(i));

    let c = ctx.clone();
    appearance.on_custom_changed(move |role, picked| {
        c.update(|st| {
            switch_to_custom(st);
            let picked = rgb(picked);
            match role {
                1 => st.custom.bubble_outgoing = Some(picked),
                2 => st.custom.bubble_incoming = Some(picked),
                3 => st.custom.background = Some(picked),
                _ => st.custom.accent = picked,
            }
        });
    });
    let c = ctx.clone();
    appearance.on_custom_reset(move |role| {
        c.update(|st| match role {
            1 => st.custom.bubble_outgoing = None,
            2 => st.custom.bubble_incoming = None,
            3 => st.custom.background = None,
            _ => {}
        });
    });
    let c = ctx.clone();
    appearance.on_wallpaper_selected(move |kind| c.update(|st| st.kind = Kind::from_index(kind)));
    let c = ctx;
    appearance.on_strength_changed(move |value| c.update(|st| st.strength = value.clamp(0.0, 1.0)));

    let timer = slint::Timer::default();
    let weak = window.as_weak();
    let mut ticks = 0u32;
    timer.start(slint::TimerMode::Repeated, POLL, move || {
        let Some(w) = weak.upgrade() else { return };
        ticks = ticks.wrapping_add(1);
        let mut st = state.borrow_mut();
        let mut changed = false;
        let scale = window_scale(&w);
        if (scale - st.scale).abs() > f32::EPSILON {
            st.scale = scale;
            changed = true;
        }
        if st.mode == Mode::System && ticks.is_multiple_of(SYSTEM_EVERY) {
            let now = system_is_dark();
            if now != st.system_dark {
                st.system_dark = now;
                changed = true;
            }
        }
        if changed {
            apply(&w, &st);
        }
    });
    timer
}

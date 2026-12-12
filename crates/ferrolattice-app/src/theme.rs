//! Applies a color scheme from `ferrolattice-theme` to the Slint `Theme`
//! global, and keeps it in sync with the system light/dark setting.

use std::{cell::RefCell, rc::Rc, time::Duration};

use ferrolattice_theme::{Mode, Palette, Rgb, Scheme};
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel};

use crate::{ChatPalette, MainWindow, Setup, Swatch, Theme, settings::Store};

/// How often the system setting is re-read while the mode is "System".
const SYSTEM_POLL: Duration = Duration::from_secs(5);

struct State {
    scheme_index: usize,
    mode: Mode,
    system_dark: bool,
}

fn color(c: Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(c.r, c.g, c.b)
}

fn swatch(name: &str, c: Rgb) -> Swatch {
    Swatch {
        name: name.into(),
        color: color(c),
        hex: format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b).into(),
    }
}

fn apply_palette(window: &MainWindow, p: &Palette) {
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
    theme.set_unread_badge(color(p.unread_badge));
    theme.set_chat_wallpaper_pattern(color(p.chat_wallpaper_pattern));
    theme.set_chat_wallpaper_tile(crate::wallpaper::tile(p.chat_wallpaper_pattern));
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
    let scheme: &Scheme = &schemes[state.scheme_index.min(schemes.len() - 1)];
    let dark = state.mode.is_dark(state.system_dark);
    apply_palette(window, scheme.palette(dark));
    let theme = window.global::<Theme>();
    theme.set_dark(dark);
    let previews: Vec<ChatPalette> = schemes
        .iter()
        .map(|scheme| {
            let p = scheme.palette(dark);
            ChatPalette {
                scheme_id: scheme.id.as_str().into(),
                background: color(p.background),
                incoming: color(p.bubble_incoming),
                outgoing: color(p.bubble_outgoing),
                text_color: color(p.text_primary),
            }
        })
        .collect();
    theme.set_chat_palettes(ModelRc::new(VecModel::from(previews)));
    theme.set_scheme_index(i32::try_from(state.scheme_index).unwrap_or(0));
    theme.set_mode_index(match state.mode {
        Mode::System => 0,
        Mode::Light => 1,
        Mode::Dark => 2,
    });
}

/// Sets up the theme: initial scheme, callbacks for switching at runtime and
/// polling of the system setting. The returned timer must stay alive as long
/// as the window.
pub fn init(window: &MainWindow, preferences: Rc<RefCell<Store>>) -> slint::Timer {
    let schemes = ferrolattice_theme::builtin();
    let names: Vec<SharedString> = schemes.iter().map(|s| s.name.as_str().into()).collect();
    let theme = window.global::<Theme>();
    theme.set_scheme_names(ModelRc::new(VecModel::from(names)));

    let default_index = schemes
        .iter()
        .position(|s| s.id == ferrolattice_theme::DEFAULT_SCHEME_ID)
        .unwrap_or(0);
    let state = {
        let preferences = preferences.borrow();
        Rc::new(RefCell::new(State {
            scheme_index: schemes
                .iter()
                .position(|scheme| scheme.id == preferences.preferences.scheme)
                .unwrap_or(default_index),
            mode: Mode::from_index(preferences.preferences.mode),
            system_dark: ferrolattice_theme::system_is_dark(),
        }))
    };
    apply(window, &state.borrow());

    let weak = window.as_weak();
    let s = Rc::clone(&state);
    let config = Rc::clone(&preferences);
    window.on_scheme_selected(move |i| {
        let Some(w) = weak.upgrade() else { return };
        let count = w.global::<Theme>().get_scheme_names().row_count();
        let mut st = s.borrow_mut();
        st.scheme_index = usize::try_from(i).unwrap_or(0).min(count.saturating_sub(1));
        apply(&w, &st);
        if !w.get_show_theme_demo() {
            let mut store = config.borrow_mut();
            store
                .preferences
                .scheme
                .clone_from(&schemes[st.scheme_index].id);
            store.save(&w.global::<Setup>());
        }
    });

    let weak = window.as_weak();
    let s = Rc::clone(&state);
    window.on_mode_selected(move |i| {
        let Some(w) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.mode = Mode::from_index(i);
        st.system_dark = ferrolattice_theme::system_is_dark();
        apply(&w, &st);
        if !w.get_show_theme_demo() {
            let mut store = preferences.borrow_mut();
            store.preferences.mode = w.global::<Theme>().get_mode_index();
            store.save(&w.global::<Setup>());
        }
    });

    let timer = slint::Timer::default();
    let weak = window.as_weak();
    timer.start(slint::TimerMode::Repeated, SYSTEM_POLL, move || {
        let Some(w) = weak.upgrade() else { return };
        let mut st = state.borrow_mut();
        if st.mode != Mode::System {
            return;
        }
        let now = ferrolattice_theme::system_is_dark();
        if now != st.system_dark {
            st.system_dark = now;
            apply(&w, &st);
        }
    });
    timer
}

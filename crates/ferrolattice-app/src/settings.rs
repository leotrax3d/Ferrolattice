//! Local desktop preferences. Credentials, account identifiers and recovery
//! keys are never stored here.

use std::{
    cell::RefCell,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    rc::Rc,
};

use serde::{Deserialize, Serialize};
use slint::ComponentHandle as _;

use crate::{AppState, MainWindow, Setup};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Language {
    En,
    De,
}

impl Language {
    fn system() -> Self {
        let locale = sys_locale::get_locale().unwrap_or_default();
        match locale.split(['-', '_']).next() {
            Some("de") => Self::De,
            _ => Self::En,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::De => "de",
        }
    }
}

// These options are independent switches exposed by the setup wizard.
#[allow(clippy::struct_excessive_bools)]
#[derive(Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Preferences {
    completed: bool,
    language: Language,
    pub scheme: String,
    pub mode: i32,
    notifications: bool,
    sound: bool,
    preview: bool,
    autostart: bool,
    close_to_tray: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            completed: false,
            language: Language::system(),
            scheme: ferrolattice_theme::DEFAULT_SCHEME_ID.into(),
            mode: 0,
            notifications: true,
            sound: true,
            preview: false,
            autostart: false,
            close_to_tray: true,
        }
    }
}

pub(crate) struct Store {
    persistent: bool,
    path: Option<PathBuf>,
    pub preferences: Preferences,
}

impl Store {
    fn load(persistent: bool) -> Self {
        let path = if persistent {
            directories::ProjectDirs::from("org", "Ferrolattice", "Ferrolattice")
                .map(|dirs| dirs.config_dir().join("preferences.json"))
        } else {
            None
        };
        Self::from_path(path, persistent)
    }

    fn from_path(path: Option<PathBuf>, persistent: bool) -> Self {
        let preferences = path
            .as_deref()
            .and_then(|path| match File::open(path) {
                Ok(file) => match serde_json::from_reader(file) {
                    Ok(preferences) => Some(preferences),
                    Err(error) => {
                        tracing::warn!(kind = ?error.classify(), "could not read desktop preferences");
                        None
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => {
                    tracing::warn!(%error, "could not open desktop preferences");
                    None
                }
            })
            .unwrap_or_default();
        Self {
            persistent,
            path,
            preferences,
        }
    }

    pub fn save(&self, setup: &Setup<'_>) -> bool {
        let result = if self.persistent {
            self.path
                .as_deref()
                .ok_or_else(|| io::Error::other("no desktop preferences directory"))
                .and_then(|path| self.write(path))
        } else {
            Ok(())
        };
        setup.set_save_failed(result.is_err());
        if let Err(error) = result {
            tracing::warn!(%error, "could not write desktop preferences");
            return false;
        }
        true
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("no parent for desktop preferences"))?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file_mut(), &self.preferences)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

fn apply_language(setup: &Setup<'_>, language: Language) {
    if let Err(error) = slint::select_bundled_translation(language.code()) {
        tracing::warn!(%error, "could not switch the desktop language");
    }
    setup.set_german(matches!(language, Language::De));
}

pub(crate) fn install(window: &MainWindow) -> Rc<RefCell<Store>> {
    let mock = ferrolattice_core::MOCK_BACKEND_ENABLED;
    let store = Store::load(!mock && !window.get_show_theme_demo());
    let setup = window.global::<Setup>();
    let prefs = &store.preferences;
    apply_language(&setup, prefs.language);
    setup.set_completed(prefs.completed || mock);
    setup.set_active(!setup.get_completed());
    setup.set_notifications(prefs.notifications);
    setup.set_sound(prefs.sound);
    setup.set_preview(prefs.preview);
    setup.set_autostart(prefs.autostart);
    setup.set_close_to_tray(prefs.close_to_tray);
    let weak = window.as_weak();
    setup.on_toggle_autostart(move || {
        let Some(window) = weak.upgrade() else { return };
        let setup = window.global::<Setup>();
        if setup.get_autostart_pending() {
            return;
        }
        let enabled = !setup.get_autostart();
        if mock || window.get_show_theme_demo() {
            setup.set_autostart(enabled);
            setup.invoke_options_changed();
            return;
        }
        setup.set_autostart_pending(true);
        setup.set_autostart_error(false);
        let target = window.as_weak();
        let result = std::thread::Builder::new()
            .name("ferrolattice-autostart".into())
            .spawn(move || {
                let success = crate::autostart::change(enabled).is_ok();
                let _ = target.upgrade_in_event_loop(move |window| {
                    let setup = window.global::<Setup>();
                    setup.set_autostart_pending(false);
                    setup.set_autostart_error(!success);
                    if success {
                        setup.set_autostart(enabled);
                        setup.invoke_options_changed();
                    }
                });
            });
        if result.is_err() {
            setup.set_autostart_pending(false);
            setup.set_autostart_error(true);
        }
    });

    let store = Rc::new(RefCell::new(store));
    let state = Rc::clone(&store);
    let weak = window.as_weak();
    setup.on_language_selected(move |german| {
        let Some(window) = weak.upgrade() else { return };
        let setup = window.global::<Setup>();
        let language = if german { Language::De } else { Language::En };
        apply_language(&setup, language);
        let mut state = state.borrow_mut();
        state.preferences.language = language;
        state.save(&setup);
    });

    let state = Rc::clone(&store);
    let weak = window.as_weak();
    setup.on_options_changed(move || {
        let Some(window) = weak.upgrade() else { return };
        let setup = window.global::<Setup>();
        let mut state = state.borrow_mut();
        state.preferences.notifications = setup.get_notifications();
        state.preferences.sound = setup.get_sound();
        state.preferences.preview = setup.get_preview();
        state.preferences.autostart = setup.get_autostart();
        state.preferences.close_to_tray = setup.get_close_to_tray();
        state.save(&setup);
    });

    let state = Rc::clone(&store);
    let weak = window.as_weak();
    setup.on_finish(move || {
        let Some(window) = weak.upgrade() else { return };
        if window.global::<AppState>().get_screen() != 2 {
            return;
        }
        let setup = window.global::<Setup>();
        let mut state = state.borrow_mut();
        let was_completed = state.preferences.completed;
        state.preferences.completed = true;
        if state.save(&setup) {
            setup.set_completed(true);
            setup.set_active(false);
        } else {
            state.preferences.completed = was_completed;
        }
    });

    store
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_replace_existing_file() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config").join("preferences.json");
        let mut store = Store::from_path(Some(path.clone()), true);
        assert!(!store.preferences.completed);
        assert!(!store.preferences.preview);
        store.preferences.language = Language::De;
        store.preferences.scheme = "forest".to_owned();
        store.preferences.mode = 2;
        store.preferences.notifications = false;
        store.preferences.sound = false;
        store.preferences.preview = true;
        store.preferences.autostart = true;
        store.preferences.close_to_tray = false;
        store.write(&path)?;
        store.preferences.completed = true;
        store.write(&path)?;

        let prefs = Store::from_path(Some(path), true).preferences;
        assert!(prefs.completed);
        assert_eq!(prefs.language.code(), "de");
        assert_eq!(prefs.scheme, "forest");
        assert_eq!(prefs.mode, 2);
        assert!(!prefs.notifications);
        assert!(!prefs.sound);
        assert!(prefs.preview);
        assert!(prefs.autostart);
        assert!(!prefs.close_to_tray);
        Ok(())
    }

    #[test]
    fn missing_fields_use_defaults() -> serde_json::Result<()> {
        let prefs: Preferences = serde_json::from_str(r#"{"language":"en","completed":true}"#)?;
        assert!(prefs.completed);
        assert_eq!(prefs.language.code(), "en");
        assert!(prefs.notifications);
        assert!(!prefs.preview);
        assert!(!prefs.autostart);
        assert!(prefs.close_to_tray);
        Ok(())
    }
}

#![cfg(target_os = "android")]

use std::{path::PathBuf, sync::OnceLock};

include!("app.rs");

static CONFIG: OnceLock<slint::android::android_activity::ConfigurationRef> = OnceLock::new();

fn system_is_dark() -> bool {
    use slint::android::android_activity::ndk::configuration::UiModeNight;
    CONFIG
        .get()
        .is_some_and(|c| c.ui_mode_night() == UiModeNight::Yes)
}

static FILES: OnceLock<PathBuf> = OnceLock::new();

fn android_data_dir() -> Option<PathBuf> {
    FILES.get().cloned()
}

// android-activity links exactly one Rust entry point under this symbol.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    let _ = CONFIG.set(app.config());
    if let Some(path) = app.internal_data_path() {
        let _ = FILES.set(path);
    }
    if slint::android::init_with_event_listener(app, state::android_event).is_err() {
        return;
    }
    if main().is_err() {
        tracing::error!("Android application stopped with an error");
    }
}

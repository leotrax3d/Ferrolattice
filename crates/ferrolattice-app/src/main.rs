//! Ferrolattice desktop app: starts the backend and shows the Slint UI.

// Release builds on Windows are GUI programs without a console window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod autostart;
mod bench;
mod bridge;
mod convert;
mod emoji;
mod emoji_images;
mod errors;
mod format;
mod instance;
mod lists;
mod media;
mod notifications;
mod platform;
mod search;
mod settings;
mod state;
mod theme;
mod tray;
mod wallpaper;

use anyhow::Context as _;
use slint::ComponentHandle as _;

slint::include_modules!();

/// Application ID: Wayland `app_id`, X11 class, `.desktop` file name, icon name.
const APP_ID: &str = "io.github.leotrax3d.Ferrolattice";

fn main() -> anyhow::Result<()> {
    let process_start = std::time::Instant::now();
    init_logging();
    let theme_demo = std::env::args().any(|a| a == "--theme-demo");
    let minimized = std::env::args().any(|a| a == "--minimized");
    // A second start only asks the running instance to come forward.
    let instance = if theme_demo {
        None
    } else {
        match instance::Instance::acquire(ferrolattice_core::MOCK_BACKEND_ENABLED) {
            Ok(Some(instance)) => Some(std::rc::Rc::new(instance)),
            Ok(None) => return Ok(()),
            Err(error) => {
                tracing::warn!(%error, "single-instance check failed; continuing");
                None
            }
        }
    };
    // Create the window first: this initializes the Slint backend, which
    // `invoke_from_event_loop` in the event bridge relies on.
    let window = MainWindow::new().context("could not create the main window")?;
    // On Wayland the compositor finds the icon through this ID and the
    // installed `io.github.leotrax3d.Ferrolattice.desktop` file (X11: WM_CLASS).
    if let Err(error) = slint::set_xdg_app_id(APP_ID) {
        tracing::debug!(%error, "could not set the application ID");
    }

    // `--theme-demo` shows the page with all design tokens (see CLAUDE.md).
    window.set_show_theme_demo(theme_demo);
    window
        .global::<AppState>()
        .set_reduced_motion(platform::prefers_reduced_motion());
    emoji_images::install(&window);
    let preferences = settings::install(&window);
    let _theme_timer = theme::init(&window, preferences);
    if window.get_show_theme_demo() {
        return window.run().context("the theme demo event loop failed");
    }

    let (backend, events) = ferrolattice_core::spawn().context("could not start the backend")?;
    let bridge = bridge::spawn(events)?;

    state::install(&window, backend);
    // Keeps the desktop timer (tray, notifications, activation) alive.
    let _desktop_timer = state::install_desktop(&window, instance, minimized)
        .context("could not show the main window")?;

    // Opt-in probe for measurements (`FERROLATTICE_BENCH`), see bench.rs.
    let _bench = bench::enabled().then(|| bench::start(&window, process_start));
    tracing::debug!(
        elapsed_ms = process_start.elapsed().as_millis(),
        "window shown, entering the event loop"
    );
    slint::run_event_loop_until_quit().context("the UI event loop failed")?;
    state::shutdown_desktop();

    // Take the handle out of the UI state again: shutting down joins the thread.
    if let Some(backend) = state::take_backend() {
        backend.shutdown().context("backend did not stop cleanly")?;
    }
    bridge
        .join()
        .map_err(|_| anyhow::anyhow!("event bridge thread panicked"))?;
    Ok(())
}

/// Logs to stderr. The level is set with `RUST_LOG` (default: `info`).
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

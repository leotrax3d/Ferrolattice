#[cfg(not(target_os = "android"))]
mod autostart;
#[cfg(not(target_os = "android"))]
mod bench;
mod bridge;
mod convert;
mod emoji;
mod emoji_images;
mod errors;
mod format;
#[cfg(not(target_os = "android"))]
mod instance;
mod lists;
mod media;
#[cfg(not(target_os = "android"))]
mod notifications;
mod platform;
mod search;
mod settings;
mod state;
mod theme;
#[cfg(not(target_os = "android"))]
mod tray;
mod wallpaper;

use anyhow::Context as _;
use slint::ComponentHandle as _;

slint::include_modules!();

/// Application ID: Wayland `app_id`, X11 class, `.desktop` file name, icon name.
#[cfg(not(target_os = "android"))]
const APP_ID: &str = "io.github.leotrax3d.Ferrolattice";

fn main() -> anyhow::Result<()> {
    let process_start = std::time::Instant::now();
    init_logging();
    let theme_demo = !cfg!(target_os = "android") && std::env::args().any(|a| a == "--theme-demo");
    #[cfg(not(target_os = "android"))]
    let minimized = std::env::args().any(|a| a == "--minimized");
    // A second start only asks the running instance to come forward.
    #[cfg(not(target_os = "android"))]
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
    #[cfg(not(target_os = "android"))]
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

    #[cfg(not(target_os = "android"))]
    let started = ferrolattice_core::spawn();
    #[cfg(target_os = "android")]
    let started = if ferrolattice_core::MOCK_BACKEND_ENABLED {
        ferrolattice_core::spawn()
    } else {
        let files = android_data_dir().context("missing Android files directory")?;
        ferrolattice_core::spawn_with(ferrolattice_core::BackendConfig::android(&files)?)
    };
    let (backend, events) = started.context("could not start the backend")?;
    let bridge = bridge::spawn(events)?;

    state::install(&window, backend);
    // Keeps the desktop timer (tray, notifications, activation) alive.
    #[cfg(not(target_os = "android"))]
    let _desktop_timer = state::install_desktop(&window, instance, minimized)
        .context("could not show the main window")?;

    // Opt-in probe for measurements (`FERROLATTICE_BENCH`), see bench.rs.
    #[cfg(not(target_os = "android"))]
    let _bench = bench::enabled().then(|| bench::start(&window, process_start));
    tracing::debug!(
        elapsed_ms = process_start.elapsed().as_millis(),
        "window shown, entering the event loop"
    );
    #[cfg(not(target_os = "android"))]
    slint::run_event_loop_until_quit().context("the UI event loop failed")?;
    #[cfg(not(target_os = "android"))]
    state::shutdown_desktop();

    #[cfg(target_os = "android")]
    window.run().context("the Android event loop failed")?;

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
    // A browser launch URL can contain a short-lived call capability.
    let filter = match "webbrowser=off".parse() {
        Ok(directive) => filter.add_directive(directive),
        Err(_) => filter,
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .try_init()
        .ok();
}

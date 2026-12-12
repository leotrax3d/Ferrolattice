//! Forwards backend events to the UI thread.

use std::thread::{self, JoinHandle};

use anyhow::Context as _;
use ferrolattice_core::{Event, EventReceiver};
use slint::Weak;

use crate::MainWindow;

/// Starts a thread that waits for backend events and applies each one on the
/// Slint event loop. The thread ends when the backend has stopped.
pub fn spawn(
    window: Weak<MainWindow>,
    mut events: EventReceiver,
) -> anyhow::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("ferrolattice-ui-bridge".to_owned())
        .spawn(move || {
            while let Some(event) = events.blocking_recv() {
                let window = window.clone();
                // Fails only once the event loop has quit; later events are
                // irrelevant then, but keep draining until the backend stops.
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(window) = window.upgrade() {
                        apply(&window, &event);
                    }
                });
            }
        })
        .context("could not start the event bridge thread")
}

/// Applies one backend event to the UI. Runs on the UI thread.
fn apply(window: &MainWindow, event: &Event) {
    tracing::debug!(?event, "backend event");
    match event {
        Event::Ready => window.set_backend_ready(true),
        Event::Stopped => window.set_backend_ready(false),
        // `Pong` only confirms the round trip (visible in the debug log).
        // `Event` is non-exhaustive: new events are ignored until the UI handles them.
        _ => {}
    }
}

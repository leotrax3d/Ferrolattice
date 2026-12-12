//! Forwards backend events to the UI thread.

use std::thread::{self, JoinHandle};

use crate::state;
use anyhow::Context as _;
use ferrolattice_core::EventReceiver;

/// Starts a thread that waits for backend events and applies each one on the
/// Slint event loop (see `state::Ui::apply`). The thread ends when the backend
/// has stopped.
pub fn spawn(mut events: EventReceiver) -> anyhow::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("ferrolattice-ui-bridge".to_owned())
        .spawn(move || {
            while let Some(event) = events.blocking_recv() {
                tracing::debug!(?event, "backend event");
                // Fails only once the event loop has quit; later events are
                // irrelevant then, but keep draining until the backend stops.
                let _ = slint::invoke_from_event_loop(move || {
                    state::with(|ui| ui.apply(event));
                });
            }
        })
        .context("could not start the event bridge thread")
}

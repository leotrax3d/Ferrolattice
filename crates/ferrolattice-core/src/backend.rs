//! The backend thread: its own tokio runtime, fed by a command channel and
//! reporting through an event channel.

use std::thread::{self, JoinHandle};

use tokio::sync::mpsc;

use crate::{Command, CoreError, Event};

const THREAD_NAME: &str = "ferrolattice-backend";

/// Receiving end of the backend's event channel.
///
/// The channel is unbounded so the backend never waits on a slow UI. Call
/// [`mpsc::UnboundedReceiver::blocking_recv`] from a plain thread or `recv().await`
/// from async code. It yields `None` once the backend has stopped.
pub type EventReceiver = mpsc::UnboundedReceiver<Event>;

/// Handle to a running backend, used to send [`Command`]s.
///
/// Dropping the handle shuts the backend down and waits for its thread.
#[derive(Debug)]
pub struct BackendHandle {
    commands: mpsc::UnboundedSender<Command>,
    thread: Option<JoinHandle<()>>,
}

/// Starts the backend on its own thread with its own tokio runtime.
///
/// Returns the handle for sending commands and the receiver for the events the
/// backend emits. The first event is always [`Event::Ready`], the last one
/// [`Event::Stopped`].
///
/// # Errors
///
/// Fails if the runtime cannot be built or the thread cannot be spawned.
pub fn spawn() -> Result<(BackendHandle, EventReceiver), CoreError> {
    // A current-thread runtime keeps the thread count and memory low; the
    // backend is I/O bound.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_name(THREAD_NAME)
        .build()
        .map_err(CoreError::Runtime)?;

    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();

    let thread = thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || runtime.block_on(run(command_rx, event_tx)))
        .map_err(CoreError::ThreadSpawn)?;

    let handle = BackendHandle {
        commands: command_tx,
        thread: Some(thread),
    };
    Ok((handle, event_rx))
}

impl BackendHandle {
    /// Queues a command for the backend. Never blocks.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::BackendStopped`] if the backend is no longer running.
    pub fn send(&self, command: Command) -> Result<(), CoreError> {
        self.commands
            .send(command)
            .map_err(|_| CoreError::BackendStopped)
    }

    /// Asks the backend to stop and waits until its thread has finished.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::BackendPanicked`] if the backend thread panicked.
    pub fn shutdown(mut self) -> Result<(), CoreError> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> Result<(), CoreError> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        // If the backend already stopped on its own, the send fails; joining
        // is still correct.
        let _ = self.commands.send(Command::Shutdown);
        thread.join().map_err(|_| CoreError::BackendPanicked)
    }
}

impl Drop for BackendHandle {
    fn drop(&mut self) {
        if let Err(error) = self.stop_and_join() {
            tracing::error!(%error, "backend did not stop cleanly");
        }
    }
}

/// The backend's main loop.
async fn run(mut commands: mpsc::UnboundedReceiver<Command>, events: mpsc::UnboundedSender<Event>) {
    tracing::debug!("backend started");
    let emit = |event: Event| events.send(event).is_ok();

    if emit(Event::Ready) {
        while let Some(command) = commands.recv().await {
            let keep_running = match command {
                Command::Ping(token) => emit(Event::Pong(token)),
                Command::Shutdown => false,
            };
            if !keep_running {
                break;
            }
        }
    }

    // Close the command channel before announcing the stop, so that any
    // `send` after `Event::Stopped` reliably fails.
    drop(commands);
    // The receiver may already be gone; nobody is left to tell in that case.
    let _ = emit(Event::Stopped);
    tracing::debug!("backend stopped");
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Receives the next event, failing the test instead of hanging forever.
    fn next(events: &mut EventReceiver) -> Option<Event> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .ok()?;
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .ok()
                .flatten()
        })
    }

    #[test]
    fn starts_with_ready() -> Result<(), CoreError> {
        let (backend, mut events) = spawn()?;
        assert_eq!(next(&mut events), Some(Event::Ready));
        backend.shutdown()
    }

    #[test]
    fn answers_ping_with_matching_pong() -> Result<(), CoreError> {
        let (backend, mut events) = spawn()?;
        assert_eq!(next(&mut events), Some(Event::Ready));

        backend.send(Command::Ping(7))?;
        backend.send(Command::Ping(42))?;
        assert_eq!(next(&mut events), Some(Event::Pong(7)));
        assert_eq!(next(&mut events), Some(Event::Pong(42)));
        backend.shutdown()
    }

    #[test]
    fn shutdown_emits_stopped_and_closes_channel() -> Result<(), CoreError> {
        let (backend, mut events) = spawn()?;
        assert_eq!(next(&mut events), Some(Event::Ready));

        backend.shutdown()?;
        assert_eq!(next(&mut events), Some(Event::Stopped));
        assert_eq!(next(&mut events), None);
        Ok(())
    }

    #[test]
    fn send_after_shutdown_command_fails() -> Result<(), CoreError> {
        let (backend, mut events) = spawn()?;
        backend.send(Command::Shutdown)?;
        assert_eq!(next(&mut events), Some(Event::Ready));
        assert_eq!(next(&mut events), Some(Event::Stopped));

        assert!(matches!(
            backend.send(Command::Ping(1)),
            Err(CoreError::BackendStopped)
        ));
        backend.shutdown()
    }

    #[test]
    fn dropping_handle_stops_backend() -> Result<(), CoreError> {
        let (backend, mut events) = spawn()?;
        assert_eq!(next(&mut events), Some(Event::Ready));

        drop(backend);
        assert_eq!(next(&mut events), Some(Event::Stopped));
        assert_eq!(next(&mut events), None);
        Ok(())
    }

    #[test]
    fn stops_when_event_receiver_is_dropped() -> Result<(), CoreError> {
        let (backend, events) = spawn()?;
        drop(events);
        // The backend notices the closed event channel on its next event and
        // stops; shutdown must still join cleanly.
        let _ = backend.send(Command::Ping(1));
        backend.shutdown()
    }
}

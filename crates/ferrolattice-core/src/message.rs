/// A request from the UI to the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
    /// Liveness check; the backend answers with [`Event::Pong`] carrying the same value.
    Ping(u64),
    /// Stop the backend. It answers with [`Event::Stopped`] and ends its thread.
    Shutdown,
}

/// A notification from the backend to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// The backend has started and is ready to accept commands.
    Ready,
    /// Answer to [`Command::Ping`].
    Pong(u64),
    /// The backend has stopped; no further events follow.
    Stopped,
}

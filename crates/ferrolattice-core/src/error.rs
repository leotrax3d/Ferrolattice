use thiserror::Error;

/// Errors returned by the backend API.
#[derive(Debug, Error)]
pub enum CoreError {
    /// The async runtime for the backend could not be created.
    #[error("failed to build the backend runtime")]
    Runtime(#[source] std::io::Error),

    /// The operating system refused to start the backend thread.
    #[error("failed to spawn the backend thread")]
    ThreadSpawn(#[source] std::io::Error),

    /// The backend has already stopped and no longer accepts commands.
    #[error("the backend is not running")]
    BackendStopped,

    /// The backend thread panicked.
    #[error("the backend thread panicked")]
    BackendPanicked,
}

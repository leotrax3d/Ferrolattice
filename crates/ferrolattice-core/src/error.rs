#[cfg(target_os = "android")]
use keyring_core as keyring;
use matrix_sdk::{
    ClientBuildError, HttpError, authentication::oauth::OAuthError, ruma::api::error::ErrorKind,
};
use thiserror::Error;

/// Errors returned by the backend API and used inside the backend.
///
/// Errors from background work reach the UI as [`crate::Event::Error`] with
/// the [`UserError`] from [`CoreError::user_error`].
#[derive(Debug, Error)]
#[non_exhaustive]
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

    /// No platform data/cache directory could be determined.
    #[error("no data directory available on this system")]
    NoDataDir,

    /// A user-facing error without a more specific source.
    #[error("{0:?}")]
    User(UserError),

    /// Error from the Matrix SDK.
    #[error("matrix error")]
    Matrix(#[from] matrix_sdk::Error),

    /// HTTP error from the Matrix SDK.
    #[error("http error")]
    Http(#[from] HttpError),

    /// Building the Matrix client (discovery, store) failed.
    #[error("client build error")]
    ClientBuild(#[from] ClientBuildError),

    /// OAuth 2.0 error.
    #[error("oauth error")]
    OAuth(#[from] OAuthError),

    /// The OS keyring failed.
    #[error("keyring error")]
    Keyring(#[from] keyring::Error),

    /// File system error.
    #[error("i/o error")]
    Io(#[from] std::io::Error),

    /// (De)serialisation of stored data failed.
    #[error("invalid stored data")]
    Json(#[from] serde_json::Error),

    /// Timeline error.
    #[error("timeline error")]
    Timeline(#[from] matrix_sdk_ui::timeline::Error),

    /// Sync service / room list error.
    #[error("sync service error")]
    SyncService(#[from] matrix_sdk_ui::sync_service::Error),

    /// Room list service error.
    #[error("room list error")]
    RoomList(#[from] matrix_sdk_ui::room_list_service::Error),
}

/// Errors as the user should see them. The UI maps each to a translated,
/// non-technical message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UserError {
    /// The server name could not be resolved to a Matrix homeserver.
    HomeserverNotFound,
    /// No connection to the homeserver (offline, DNS, TLS, timeout).
    ServerUnreachable,
    /// The server offers no login method this app supports.
    LoginMethodUnsupported,
    /// Wrong user name or password.
    InvalidCredentials,
    /// The account was deactivated or locked.
    AccountDeactivated,
    /// Too many attempts; try again later.
    RateLimited,
    /// The browser login was cancelled or failed.
    LoginCancelled,
    /// The browser could not be opened; the URL from
    /// [`crate::Event::LoginInBrowser`] must be opened manually.
    BrowserUnavailable,
    /// A login is already running, or the user is already logged in.
    AlreadyLoggedIn,
    /// The action needs a logged-in session.
    NotLoggedIn,
    /// The system keyring (Secret Service / Credential Manager) is not
    /// available or refused access.
    KeyringUnavailable,
    /// The stored session is missing its keyring entry or is unreadable;
    /// the user must log in again.
    SessionCorrupted,
    /// The server ended the session (logged out elsewhere, token expired).
    SessionExpired,
    /// Local storage (disk, database) failed.
    StorageFailed,
    /// The room is unknown.
    RoomNotFound,
    /// The action needs the room to be open.
    RoomNotOpen,
    /// The server refused the action (missing permission).
    Forbidden,
    /// Joining or rejecting an invite failed.
    InviteFailed,
    /// Leaving a room failed.
    LeaveFailed,
    /// Sending a message failed.
    SendFailed,
    /// Loading older messages failed.
    PaginationFailed,
    /// Loading, saving or opening a media file failed.
    MediaFailed,
    /// The file to send could not be read or is too large.
    FileUnreadable,
    /// No microphone is available or access was refused.
    MicrophoneUnavailable,
    /// Joining a room of a space failed.
    JoinFailed,
    /// The rooms of a space could not be loaded.
    SpaceUnavailable,
    /// A thread or the thread list could not be loaded.
    ThreadUnavailable,
    /// No Matrix user with this ID exists, or the ID is malformed.
    UserNotFound,
    /// The user directory could not be searched.
    UserSearchFailed,
    /// Searching the messages of a chat failed.
    SearchFailed,
    /// A new chat or group could not be created.
    ChatCreateFailed,
    /// A change to the chat (name, description, picture, members) failed.
    ChatChangeFailed,
    /// The server (or the other device) cannot do QR code sign-in.
    QrUnsupported,
    /// The QR code or the sign-in request expired.
    QrExpired,
    /// The check code does not match.
    QrWrongCode,
    /// The other device declined or cancelled.
    QrDeclined,
    /// Linking needs key backup or a recovery key on this device first.
    QrNoBackup,
    /// Signing in worked, but the encryption keys could not be transferred.
    QrSecretsFailed,
    /// Anything else; details are in the log.
    Unknown,
}

impl From<UserError> for CoreError {
    fn from(error: UserError) -> Self {
        Self::User(error)
    }
}

impl CoreError {
    /// The error as the user should see it.
    #[must_use]
    pub fn user_error(&self) -> UserError {
        match self {
            Self::User(error) => *error,
            Self::Matrix(error) => matrix_error(error),
            Self::Http(error) => http_error(error),
            Self::ClientBuild(error) => match error {
                ClientBuildError::AutoDiscovery(_)
                | ClientBuildError::InvalidServerName
                | ClientBuildError::Url(_)
                | ClientBuildError::MissingHomeserver => UserError::HomeserverNotFound,
                ClientBuildError::Http(error) => match http_error(error) {
                    // A server that answers but not like a homeserver.
                    UserError::Unknown => UserError::HomeserverNotFound,
                    other => other,
                },
                ClientBuildError::SqliteStore(_) => UserError::StorageFailed,
                _ => UserError::Unknown,
            },
            Self::OAuth(error) => match error {
                OAuthError::Discovery(_) => UserError::LoginMethodUnsupported,
                OAuthError::AuthorizationCode(_) => UserError::LoginCancelled,
                _ => UserError::Unknown,
            },
            Self::Keyring(_) => UserError::KeyringUnavailable,
            Self::Io(_) | Self::NoDataDir => UserError::StorageFailed,
            Self::Json(_) => UserError::SessionCorrupted,
            Self::Timeline(_)
            | Self::SyncService(_)
            | Self::RoomList(_)
            | Self::Runtime(_)
            | Self::ThreadSpawn(_)
            | Self::BackendStopped
            | Self::BackendPanicked => UserError::Unknown,
        }
    }
}

fn matrix_error(error: &matrix_sdk::Error) -> UserError {
    if let Some(kind) = error.client_api_error_kind() {
        return error_kind(kind);
    }
    match error {
        matrix_sdk::Error::Http(error) => http_error(error),
        matrix_sdk::Error::AuthenticationRequired => UserError::NotLoggedIn,
        matrix_sdk::Error::StateStore(_)
        | matrix_sdk::Error::EventCacheStore(_)
        | matrix_sdk::Error::CryptoStoreError(_)
        | matrix_sdk::Error::Io(_) => UserError::StorageFailed,
        _ => UserError::Unknown,
    }
}

pub(crate) fn http_error(error: &HttpError) -> UserError {
    if let Some(kind) = error.client_api_error_kind() {
        return error_kind(kind);
    }
    match error {
        HttpError::Reqwest(_) => UserError::ServerUnreachable,
        _ => UserError::Unknown,
    }
}

fn error_kind(kind: &ErrorKind) -> UserError {
    match kind {
        ErrorKind::Forbidden => UserError::InvalidCredentials,
        ErrorKind::UserDeactivated | ErrorKind::UserLocked | ErrorKind::UserSuspended => {
            UserError::AccountDeactivated
        }
        ErrorKind::LimitExceeded(_) => UserError::RateLimited,
        ErrorKind::UnknownToken(_) | ErrorKind::MissingToken => UserError::SessionExpired,
        ErrorKind::NotFound => UserError::RoomNotFound,
        _ => UserError::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_errors_pass_through() {
        assert_eq!(
            CoreError::from(UserError::RoomNotOpen).user_error(),
            UserError::RoomNotOpen
        );
    }

    #[test]
    fn io_errors_are_storage_errors() {
        let error = CoreError::from(std::io::Error::other("disk full"));
        assert_eq!(error.user_error(), UserError::StorageFailed);
    }

    #[test]
    fn bad_stored_json_means_corrupted_session() {
        let error = serde_json::from_str::<u32>("nope").map_err(CoreError::from);
        assert!(matches!(
            error.map_err(|e| e.user_error()),
            Err(UserError::SessionCorrupted)
        ));
    }
}

//! Maps the backend's `UserError` kinds to the codes `ui/errors.slint`
//! translates. No texts here: all user-visible strings live in Slint.

use ferrolattice_core::UserError;

pub fn code(error: UserError) -> i32 {
    match error {
        UserError::HomeserverNotFound => 1,
        UserError::ServerUnreachable => 2,
        UserError::LoginMethodUnsupported => 3,
        UserError::InvalidCredentials => 4,
        UserError::AccountDeactivated => 5,
        UserError::RateLimited => 6,
        UserError::LoginCancelled => 7,
        UserError::BrowserUnavailable => 8,
        UserError::AlreadyLoggedIn => 9,
        UserError::NotLoggedIn => 10,
        UserError::KeyringUnavailable => 11,
        UserError::SessionCorrupted => 12,
        UserError::SessionExpired => 13,
        UserError::StorageFailed => 14,
        UserError::RoomNotFound => 15,
        UserError::RoomNotOpen => 16,
        UserError::Forbidden => 17,
        UserError::InviteFailed => 18,
        UserError::SendFailed => 19,
        UserError::LeaveFailed => 21,
        UserError::PaginationFailed => 20,
        UserError::MediaFailed => 40,
        UserError::FileUnreadable => 41,
        UserError::MicrophoneUnavailable => 42,
        UserError::JoinFailed => 44,
        UserError::SpaceUnavailable => 45,
        UserError::ThreadUnavailable => 46,
        UserError::UserNotFound => 50,
        UserError::ChatCreateFailed => 51,
        UserError::UserSearchFailed => 52,
        UserError::ChatChangeFailed => 53,
        UserError::SearchFailed => 54,
        UserError::QrUnsupported => 60,
        UserError::QrExpired => 61,
        UserError::QrWrongCode => 62,
        UserError::QrDeclined => 63,
        UserError::QrNoBackup => 64,
        UserError::QrSecretsFailed => 65,
        // `UserError` is non-exhaustive: new kinds show the generic text.
        _ => 99,
    }
}

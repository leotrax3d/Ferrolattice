//! End-to-end encryption part of the UI protocol (Prompt 4): session
//! verification, emoji (SAS) verification, key backup / recovery key, the
//! device list and the trust state of users.
//!
//! Sent as [`crate::Command::Crypto`] and received as [`crate::Event::Crypto`].
//! Recovery keys and passwords travel as [`Secret`], whose `Debug` output
//! hides them and whose memory is wiped on drop.

use crate::{Secret, UserRef};

/// An encryption-related request from the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CryptoCommand {
    /// Ask another logged-in device of the user to confirm this one (emoji
    /// comparison). Progress arrives as [`CryptoEvent::Verification`].
    VerifyThisSession,
    /// Start an emoji verification with another person. The request goes to
    /// a direct chat with them (one is created if needed).
    VerifyUser {
        /// The person's Matrix ID.
        user_id: String,
    },
    /// Accept an incoming verification request
    /// ([`VerificationPhase::Requested`]).
    AcceptVerification {
        /// [`VerificationUpdate::flow_id`].
        flow_id: String,
    },
    /// The emojis on both screens are the same.
    ConfirmEmojis {
        /// [`VerificationUpdate::flow_id`].
        flow_id: String,
    },
    /// The emojis differ; the verification is cancelled as unsafe.
    EmojisDontMatch {
        /// [`VerificationUpdate::flow_id`].
        flow_id: String,
    },
    /// Cancel or decline a verification.
    CancelVerification {
        /// [`VerificationUpdate::flow_id`].
        flow_id: String,
    },

    /// Unlock this session with the recovery key: confirms the session and
    /// restores the message keys from the key backup. Answered with
    /// [`CryptoEvent::RecoveryDone`] or a [`CryptoFailure`].
    EnterRecoveryKey {
        /// The recovery key (or recovery passphrase) as typed by the user.
        key: Secret,
    },
    /// Turn on the key backup and create a recovery key. Answered with
    /// [`CryptoEvent::RecoveryKeyCreated`].
    EnableRecovery,
    /// Replace the recovery key with a new one (the old one stops working).
    /// Answered with [`CryptoEvent::RecoveryKeyCreated`].
    ResetRecoveryKey,

    /// Load the list of the user's devices ([`CryptoEvent::Devices`]).
    LoadDevices,
    /// Rename one of the user's devices; the list is sent again afterwards.
    RenameDevice {
        /// The device ID.
        device_id: String,
        /// The new name.
        name: String,
    },
    /// Sign out devices other than this one. Without `password` the server
    /// may ask for it: then [`CryptoEvent::PasswordRequired`] follows and the
    /// command should be sent again with the password.
    SignOutDevices {
        /// IDs of the devices to sign out.
        device_ids: Vec<String>,
        /// The account password, if the server asked for it.
        password: Option<Secret>,
    },
}

/// An encryption-related notification from the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CryptoEvent {
    /// The encryption state of the session changed. Sent after login and on
    /// every change.
    Status(EncryptionStatus),
    /// A verification started or moved on.
    Verification(VerificationUpdate),
    /// A new recovery key; show it once and offer to save it. It is not kept
    /// by the backend and cannot be shown again later.
    RecoveryKeyCreated(Secret),
    /// [`CryptoCommand::EnterRecoveryKey`] succeeded.
    RecoveryDone,
    /// The user's devices, this one first.
    Devices(Vec<DeviceInfo>),
    /// Devices were signed out.
    DevicesSignedOut,
    /// [`CryptoCommand::SignOutDevices`] needs the account password.
    PasswordRequired,
    /// Trust state of users (members of the open room, or users whose keys
    /// changed). Users not listed keep their state.
    UserTrust(Vec<UserTrustInfo>),
    /// The other person of the direct chat that was opened, for the shield
    /// in the chat header.
    DirectChatPartner {
        /// The open room.
        room_id: String,
        /// The other person and their trust state.
        partner: UserTrustInfo,
    },
    /// An encryption action failed; show it in the dialog that started it.
    Failed(CryptoFailure),
}

/// Encryption state of the logged-in session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncryptionStatus {
    /// Whether this session is confirmed (cross-signed).
    pub session: SessionVerification,
    /// State of the recovery key / secret storage.
    pub recovery: RecoveryStatus,
    /// Message keys are being backed up on the server.
    pub backup_enabled: bool,
    /// Another device of the user can confirm this session.
    pub has_other_devices: bool,
}

impl Default for EncryptionStatus {
    fn default() -> Self {
        Self {
            session: SessionVerification::Unknown,
            recovery: RecoveryStatus::Unknown,
            backup_enabled: false,
            has_other_devices: false,
        }
    }
}

/// Whether this session is confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionVerification {
    /// Not known yet (still starting).
    Unknown,
    /// Confirmed by the user's own identity; encrypted history is readable.
    Verified,
    /// Not confirmed: ask the user to verify with another device or the
    /// recovery key.
    Unverified,
}

/// State of the recovery key (secret storage).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecoveryStatus {
    /// Not known yet.
    Unknown,
    /// Set up and usable on this device.
    Enabled,
    /// Not set up: offer [`CryptoCommand::EnableRecovery`].
    Disabled,
    /// Set up on the account, but this device lacks the keys: offer
    /// [`CryptoCommand::EnterRecoveryKey`].
    Incomplete,
}

/// One step of an interactive verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationUpdate {
    /// Identifies the verification in later commands.
    pub flow_id: String,
    /// The other person (the user themself when verifying their own device).
    pub other_user: UserRef,
    /// The other device, when known (own device verification).
    pub other_device: Option<String>,
    /// A verification between two devices of the user.
    pub is_self_verification: bool,
    /// The other side started it.
    pub incoming: bool,
    /// What to show.
    pub phase: VerificationPhase,
}

/// The steps of an interactive verification.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VerificationPhase {
    /// Incoming request waiting for [`CryptoCommand::AcceptVerification`].
    Requested,
    /// Waiting for the other side to accept or to start.
    Waiting,
    /// Compare these emojis, then [`CryptoCommand::ConfirmEmojis`] or
    /// [`CryptoCommand::EmojisDontMatch`].
    Emojis(Vec<SasEmoji>),
    /// Confirmed here, waiting for the other side to confirm.
    Confirmed,
    /// Finished successfully.
    Done,
    /// Cancelled or failed.
    Cancelled(VerificationCancel),
}

/// One emoji of the short authentication string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SasEmoji {
    /// Index 0–63 into the emoji table of the Matrix spec; the UI uses it to
    /// show a translated name.
    pub index: u8,
    /// The emoji character.
    pub symbol: String,
    /// English name from the spec.
    pub description: String,
}

/// Why a verification ended without success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VerificationCancel {
    /// The user cancelled here.
    ByUs,
    /// The other side cancelled or declined.
    ByThem,
    /// The emojis did not match.
    Mismatch,
    /// Nobody answered in time.
    Timeout,
    /// Accepted on another device of the user.
    AcceptedElsewhere,
    /// Something else went wrong.
    Other,
}

/// One of the user's devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The device ID.
    pub device_id: String,
    /// The name, if set.
    pub display_name: Option<String>,
    /// Last activity, milliseconds since the Unix epoch.
    pub last_seen_ms: Option<u64>,
    /// This is the device the app runs on.
    pub is_current: bool,
    /// The device is confirmed (cross-signed).
    pub is_verified: bool,
}

/// Trust state of a user, shown as a shield on their avatar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UserTrust {
    /// No encryption keys known (yet).
    Unknown,
    /// Has keys, but was not verified.
    NotVerified,
    /// Verified by the user.
    Verified,
    /// Was verified, but their keys changed since: ask to verify again.
    Changed,
}

/// The trust state of one user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserTrustInfo {
    /// The Matrix ID.
    pub user_id: String,
    /// The state.
    pub trust: UserTrust,
}

/// Why an encrypted message cannot be read; the UI explains it in plain
/// words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum UtdReason {
    /// The key has not arrived (yet); it may still come.
    #[default]
    Waiting,
    /// Sent before the user joined the room.
    SentBeforeJoined,
    /// Older message; this session must be verified (or the recovery key
    /// entered) to unlock the history.
    NeedsVerification,
    /// Older message; the key backup is off, so it cannot be restored.
    NeedsBackup,
    /// The sender did not share the key with this session.
    Withheld,
    /// The sender's device or identity is not trusted.
    SenderNotTrusted,
}

/// A failed encryption action, shown in the dialog that started it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CryptoFailure {
    /// The recovery key is wrong.
    WrongRecoveryKey,
    /// Setting up or resetting the recovery failed.
    RecoveryFailed,
    /// A key backup made by another app exists; enter its recovery key first.
    BackupExists,
    /// Starting or continuing a verification failed.
    VerificationFailed,
    /// The person has no encryption keys yet, so they cannot be verified.
    UserCannotBeVerified,
    /// The password is wrong.
    WrongPassword,
    /// Renaming or signing out devices failed.
    DeviceActionFailed,
    /// No connection to the server.
    Offline,
}

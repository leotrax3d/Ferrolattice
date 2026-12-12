//! End-to-end encryption of a logged-in session: status reporting, key
//! backup and recovery key, the device list and user trust. Interactive
//! verification lives in [`crate::verification`].
//!
//! Recovery keys and passwords are only held as [`Secret`] (wiped on drop)
//! and never logged; SDK errors are logged by their `Display`, which never
//! contains key material.

use std::{
    pin::pin,
    sync::{Arc, Mutex},
};

use futures_util::StreamExt as _;
use matrix_sdk::{
    Client, HttpError, RoomMemberships,
    encryption::{
        BackupDownloadStrategy, EncryptionSettings, VerificationState,
        backups::BackupState,
        identities::UserIdentity,
        recovery::{RecoveryError, RecoveryState},
        secret_storage::SecretStorageError,
    },
    ruma::{
        OwnedDeviceId, OwnedRoomId, UserId,
        api::client::uiaa::{AuthData, MatrixUserIdentifier, Password, UserIdentifier},
    },
};
use matrix_sdk_ui::timeline::EncryptedMessage;

use crate::{
    CryptoCommand, CryptoEvent, CryptoFailure, DeviceInfo, EncryptionStatus, Event, RecoveryStatus,
    Secret, SessionVerification, UserTrust, UserTrustInfo, UtdReason,
    backend::{EventSink, Task},
    convert, verification,
};

/// Most room members whose trust is looked up when a room opens.
const MAX_TRUST_MEMBERS: usize = 200;

/// Client settings: cross-signing is set up right after the first login (the
/// password login provides the authentication it needs), a key backup is
/// created if the account has none, and keys of messages that fail to
/// decrypt are fetched from the backup.
pub(crate) fn encryption_settings() -> EncryptionSettings {
    EncryptionSettings {
        auto_enable_cross_signing: true,
        backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        auto_enable_backups: true,
    }
}

/// Maps the SDK's guess why a message cannot be decrypted.
pub(crate) fn utd_reason(message: &EncryptedMessage) -> UtdReason {
    use matrix_sdk_base::crypto::types::events::UtdCause;
    match message {
        EncryptedMessage::MegolmV1AesSha2 { cause, .. } => match cause {
            UtdCause::SentBeforeWeJoined => UtdReason::SentBeforeJoined,
            UtdCause::VerificationViolation
            | UtdCause::UnsignedDevice
            | UtdCause::UnknownDevice => UtdReason::SenderNotTrusted,
            UtdCause::HistoricalMessageAndBackupIsDisabled => UtdReason::NeedsBackup,
            UtdCause::HistoricalMessageAndDeviceIsUnverified
            | UtdCause::WithheldForUnverifiedOrInsecureDevice => UtdReason::NeedsVerification,
            UtdCause::WithheldBySender => UtdReason::Withheld,
            _ => UtdReason::Waiting,
        },
        _ => UtdReason::Waiting,
    }
}

/// Maps a user identity onto the shield shown at the avatar.
pub(crate) fn user_trust(identity: Option<&UserIdentity>) -> UserTrust {
    match identity {
        None => UserTrust::Unknown,
        Some(identity) if identity.has_verification_violation() => UserTrust::Changed,
        Some(identity) if identity.is_verified() => UserTrust::Verified,
        Some(_) => UserTrust::NotVerified,
    }
}

/// Encryption state of a session; dropping it stops its background tasks.
pub(crate) struct Crypto {
    client: Client,
    events: EventSink,
    flows: verification::Flows,
    /// The open room, whose keys are fetched from the backup after recovery.
    open_room: Arc<Mutex<Option<OwnedRoomId>>>,
    _tasks: Vec<Task>,
}

impl Crypto {
    /// Starts watching the encryption state and incoming verifications.
    pub(crate) fn start(client: &Client, events: &EventSink) -> Self {
        let flows = verification::Flows::default();
        let tasks = vec![
            Task::spawn(watch_status(client.clone(), events.clone())),
            Task::spawn(watch_identities(client.clone(), events.clone())),
            verification::listen(client, &flows, events),
        ];
        Self {
            client: client.clone(),
            events: events.clone(),
            flows,
            open_room: Arc::default(),
            _tasks: tasks,
        }
    }

    /// Handles a [`CryptoCommand`] in the background.
    pub(crate) fn handle(&self, command: CryptoCommand) {
        let client = self.client.clone();
        let events = self.events.clone();
        match command {
            CryptoCommand::VerifyThisSession
            | CryptoCommand::VerifyUser { .. }
            | CryptoCommand::AcceptVerification { .. }
            | CryptoCommand::ConfirmEmojis { .. }
            | CryptoCommand::EmojisDontMatch { .. }
            | CryptoCommand::CancelVerification { .. } => {
                verification::handle(&client, &self.flows, &events, command);
            }
            CryptoCommand::EnterRecoveryKey { key } => {
                let open_room = self.open_room.lock().map_or(None, |room| room.clone());
                tokio::spawn(async move {
                    let event = match recover(&client, &key, open_room).await {
                        Ok(()) => CryptoEvent::RecoveryDone,
                        Err(failure) => CryptoEvent::Failed(failure),
                    };
                    events.emit(Event::Crypto(event));
                });
            }
            CryptoCommand::EnableRecovery => {
                tokio::spawn(async move {
                    let recovery = client.encryption().recovery();
                    let result = recovery.enable().wait_for_backups_to_upload().await;
                    events.emit(Event::Crypto(recovery_key_event(result)));
                });
            }
            CryptoCommand::ResetRecoveryKey => {
                tokio::spawn(async move {
                    let result = client.encryption().recovery().reset_key().await;
                    events.emit(Event::Crypto(recovery_key_event(result)));
                });
            }
            CryptoCommand::LoadDevices => {
                tokio::spawn(async move { emit_devices(&client, &events).await });
            }
            CryptoCommand::RenameDevice { device_id, name } => {
                tokio::spawn(async move {
                    let device_id = OwnedDeviceId::from(device_id);
                    if let Err(error) = client.rename_device(&device_id, name.trim()).await {
                        tracing::warn!(%error, "renaming a device failed");
                        events.emit(Event::Crypto(CryptoEvent::Failed(device_failure(&error))));
                    }
                    emit_devices(&client, &events).await;
                });
            }
            CryptoCommand::SignOutDevices {
                device_ids,
                password,
            } => {
                tokio::spawn(async move {
                    let event = sign_out(&client, &device_ids, password.as_ref()).await;
                    let signed_out = event == CryptoEvent::DevicesSignedOut;
                    events.emit(Event::Crypto(event));
                    if signed_out {
                        emit_devices(&client, &events).await;
                    }
                });
            }
        }
    }

    /// Reports the trust state of the members of the room that was opened.
    pub(crate) fn room_opened(&self, room_id: &OwnedRoomId) {
        if let Ok(mut open) = self.open_room.lock() {
            *open = Some(room_id.clone());
        }
        let Some(room) = self.client.get_room(room_id) else {
            return;
        };
        let client = self.client.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            let members = match room.members(RoomMemberships::JOIN).await {
                Ok(members) => members,
                Err(error) => {
                    tracing::debug!(%error, "could not load members for trust");
                    room.members_no_sync(RoomMemberships::JOIN)
                        .await
                        .unwrap_or_default()
                }
            };
            let mut trust = Vec::new();
            for member in members.iter().take(MAX_TRUST_MEMBERS) {
                trust.push(trust_of(&client, member.user_id()).await);
            }
            let targets = room.direct_targets();
            if room.is_direct().await.unwrap_or(false)
                && targets.len() == 1
                && let Some(partner) = targets.iter().next().and_then(|t| t.as_user_id())
            {
                events.emit(Event::Crypto(CryptoEvent::DirectChatPartner {
                    room_id: room.room_id().to_string(),
                    partner: trust_of(&client, partner).await,
                }));
            }
            if !trust.is_empty() {
                events.emit(Event::Crypto(CryptoEvent::UserTrust(trust)));
            }
        });
    }
}

async fn trust_of(client: &Client, user_id: &UserId) -> UserTrustInfo {
    let identity = client
        .encryption()
        .get_user_identity(user_id)
        .await
        .ok()
        .flatten();
    UserTrustInfo {
        user_id: user_id.to_string(),
        trust: user_trust(identity.as_ref()),
    }
}

/// The current status, as the UI sees it.
async fn status(client: &Client) -> EncryptionStatus {
    let encryption = client.encryption();
    let session = match encryption.verification_state().get() {
        VerificationState::Verified => SessionVerification::Verified,
        VerificationState::Unverified => SessionVerification::Unverified,
        VerificationState::Unknown => SessionVerification::Unknown,
    };
    let recovery = match encryption.recovery().state() {
        RecoveryState::Enabled => RecoveryStatus::Enabled,
        RecoveryState::Disabled => RecoveryStatus::Disabled,
        RecoveryState::Incomplete => RecoveryStatus::Incomplete,
        RecoveryState::Unknown => RecoveryStatus::Unknown,
    };
    EncryptionStatus {
        session,
        recovery,
        backup_enabled: matches!(
            encryption.backups().state(),
            BackupState::Enabled | BackupState::Downloading
        ),
        has_other_devices: encryption
            .has_devices_to_verify_against()
            .await
            .unwrap_or(false),
    }
}

/// Emits [`CryptoEvent::Status`] at start and whenever it changes.
async fn watch_status(client: Client, events: EventSink) {
    let encryption = client.encryption();
    let mut verification = encryption.verification_state();
    let mut recovery = pin!(encryption.recovery().state_stream());
    let mut backup = pin!(encryption.backups().state_stream());
    let devices = encryption.devices_stream().await.ok();
    let mut devices = pin!(futures_util::stream::iter(devices).flatten());
    let mut last = None;
    loop {
        let current = status(&client).await;
        if last != Some(current) {
            last = Some(current);
            if !events.emit(Event::Crypto(CryptoEvent::Status(current))) {
                break;
            }
        }
        tokio::select! {
            changed = verification.next() => if changed.is_none() { break },
            changed = recovery.next() => if changed.is_none() { break },
            changed = backup.next() => if changed.is_none() { break },
            Some(_) = devices.next() => {}
        }
    }
}

/// Reports trust changes of users whose identity changed.
async fn watch_identities(client: Client, events: EventSink) {
    let Ok(stream) = client.encryption().user_identities_stream().await else {
        return;
    };
    let mut stream = pin!(stream);
    while let Some(updates) = stream.next().await {
        let trust: Vec<_> = updates
            .new
            .values()
            .chain(updates.changed.values())
            .map(|identity| UserTrustInfo {
                user_id: identity.user_id().to_string(),
                trust: user_trust(Some(identity)),
            })
            .collect();
        if !trust.is_empty() && !events.emit(Event::Crypto(CryptoEvent::UserTrust(trust))) {
            break;
        }
    }
}

/// Unlocks the session with the recovery key and fetches the keys of the
/// open room from the backup.
async fn recover(
    client: &Client,
    key: &Secret,
    open_room: Option<OwnedRoomId>,
) -> Result<(), CryptoFailure> {
    let encryption = client.encryption();
    encryption
        .recovery()
        .recover(key.expose().trim())
        .await
        .map_err(|error| {
            tracing::warn!(%error, "recovery failed");
            recovery_failure(&error)
        })?;
    // Cross-signing keys came from secret storage; make sure the device is
    // marked as confirmed even if the server has not echoed it yet.
    if let Ok(Some(device)) = encryption.get_own_device().await
        && !device.is_verified()
        && let Err(error) = device.verify().await
    {
        tracing::warn!(%error, "could not sign this device after recovery");
    }
    if let Some(room_id) = open_room
        && let Err(error) = encryption
            .backups()
            .download_room_keys_for_room(&room_id)
            .await
    {
        tracing::warn!(%error, "downloading room keys from the backup failed");
    }
    Ok(())
}

fn recovery_failure(error: &RecoveryError) -> CryptoFailure {
    match error {
        RecoveryError::BackupExistsOnServer => CryptoFailure::BackupExists,
        RecoveryError::SecretStorage(
            SecretStorageError::SecretStorageKey(_)
            | SecretStorageError::Decryption(_)
            | SecretStorageError::MissingKeyInfo { .. },
        ) => CryptoFailure::WrongRecoveryKey,
        RecoveryError::Sdk(matrix_sdk::Error::Http(error))
        | RecoveryError::SecretStorage(SecretStorageError::Sdk(matrix_sdk::Error::Http(error)))
            if is_offline(error) =>
        {
            CryptoFailure::Offline
        }
        _ => CryptoFailure::RecoveryFailed,
    }
}

fn recovery_key_event(result: Result<String, RecoveryError>) -> CryptoEvent {
    match result {
        Ok(key) => CryptoEvent::RecoveryKeyCreated(Secret::new(key)),
        Err(error) => {
            tracing::warn!(%error, "setting up the recovery key failed");
            CryptoEvent::Failed(recovery_failure(&error))
        }
    }
}

fn is_offline(error: &HttpError) -> bool {
    matches!(error, HttpError::Reqwest(_))
}

fn device_failure(error: &HttpError) -> CryptoFailure {
    if is_offline(error) {
        CryptoFailure::Offline
    } else {
        CryptoFailure::DeviceActionFailed
    }
}

/// Loads the device list and emits [`CryptoEvent::Devices`].
async fn emit_devices(client: &Client, events: &EventSink) {
    let response = match client.devices().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, "loading devices failed");
            events.emit(Event::Crypto(CryptoEvent::Failed(device_failure(&error))));
            return;
        }
    };
    let own_device = client.device_id().map(ToOwned::to_owned);
    let crypto_devices = match client.user_id() {
        Some(user_id) => client.encryption().get_user_devices(user_id).await.ok(),
        None => None,
    };
    let mut devices: Vec<DeviceInfo> = response
        .devices
        .into_iter()
        .map(|device| DeviceInfo {
            is_current: own_device.as_ref() == Some(&device.device_id),
            is_verified: crypto_devices
                .as_ref()
                .and_then(|devices| devices.get(&device.device_id))
                .is_some_and(|device| device.is_verified()),
            last_seen_ms: device.last_seen_ts.map(convert::millis),
            display_name: device.display_name,
            device_id: device.device_id.to_string(),
        })
        .collect();
    sort_devices(&mut devices);
    events.emit(Event::Crypto(CryptoEvent::Devices(devices)));
}

/// This device first, then by last activity, newest first.
fn sort_devices(devices: &mut [DeviceInfo]) {
    devices.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then(b.last_seen_ms.cmp(&a.last_seen_ms))
            .then(a.device_id.cmp(&b.device_id))
    });
}

/// Signs out devices, answering a password request of the server.
async fn sign_out(
    client: &Client,
    device_ids: &[String],
    password: Option<&Secret>,
) -> CryptoEvent {
    let own_device = client.device_id().map(ToString::to_string);
    let ids: Vec<OwnedDeviceId> = device_ids
        .iter()
        .filter(|id| Some(id.as_str()) != own_device.as_deref())
        .map(|id| OwnedDeviceId::from(id.as_str()))
        .collect();
    if ids.is_empty() {
        return CryptoEvent::DevicesSignedOut;
    }
    let Err(error) = client.delete_devices(&ids, None).await else {
        return CryptoEvent::DevicesSignedOut;
    };
    let Some(info) = error.as_uiaa_response() else {
        tracing::warn!(%error, "signing out devices failed");
        return CryptoEvent::Failed(device_failure(&error));
    };
    let (Some(password), Some(user_id)) = (password, client.user_id()) else {
        return CryptoEvent::PasswordRequired;
    };
    let auth = password_auth(user_id, password, info.session.clone());
    match client.delete_devices(&ids, Some(auth)).await {
        Ok(_) => CryptoEvent::DevicesSignedOut,
        Err(error) if error.as_uiaa_response().is_some() => {
            CryptoEvent::Failed(CryptoFailure::WrongPassword)
        }
        Err(error) => {
            tracing::warn!(%error, "signing out devices failed");
            CryptoEvent::Failed(device_failure(&error))
        }
    }
}

fn password_auth(user_id: &UserId, password: &Secret, session: Option<String>) -> AuthData {
    let mut auth = Password::new(
        UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id.to_string())),
        password.expose().to_owned(),
    );
    auth.session = session;
    AuthData::Password(auth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::OwnedUserId;

    fn device(id: &str, current: bool, seen: Option<u64>) -> DeviceInfo {
        DeviceInfo {
            device_id: id.to_owned(),
            display_name: None,
            last_seen_ms: seen,
            is_current: current,
            is_verified: false,
        }
    }

    #[test]
    fn current_device_first_then_newest() {
        let mut devices = vec![
            device("A", false, Some(1)),
            device("B", false, None),
            device("C", true, Some(0)),
            device("D", false, Some(5)),
        ];
        sort_devices(&mut devices);
        let order: Vec<_> = devices.iter().map(|d| d.device_id.as_str()).collect();
        assert_eq!(order, ["C", "D", "A", "B"]);
    }

    #[test]
    fn settings_enable_cross_signing_and_backups() {
        let settings = encryption_settings();
        assert!(settings.auto_enable_cross_signing);
        assert!(settings.auto_enable_backups);
        assert_eq!(
            settings.backup_download_strategy,
            BackupDownloadStrategy::AfterDecryptionFailure
        );
    }

    #[test]
    fn missing_identity_is_unknown_trust() {
        assert_eq!(user_trust(None), UserTrust::Unknown);
    }

    #[test]
    fn unknown_encryption_algorithm_waits() {
        assert_eq!(utd_reason(&EncryptedMessage::Unknown), UtdReason::Waiting);
    }

    #[test]
    fn backup_on_server_asks_for_the_key() {
        assert_eq!(
            recovery_failure(&RecoveryError::BackupExistsOnServer),
            CryptoFailure::BackupExists
        );
    }

    #[test]
    fn password_auth_keeps_session() {
        let auth = password_auth(
            &OwnedUserId::try_from("@a:b").unwrap_or_else(|_| unreachable!()),
            &Secret::new("pw"),
            Some("s1".to_owned()),
        );
        let AuthData::Password(password) = auth else {
            unreachable!("password auth expected");
        };
        assert_eq!(password.session.as_deref(), Some("s1"));
        // `Debug` of the auth data must not print the password.
        assert!(!format!("{password:?}").contains("pw\""));
    }
}

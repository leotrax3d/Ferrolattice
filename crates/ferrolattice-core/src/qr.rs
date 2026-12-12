//! QR code sign-in (this device is new) and device linking (this device is
//! signed in), both MSC4108 with the OAuth 2.0 device authorization grant.
//!
//! The SDK drives the protocol; this module forwards its progress as
//! [`QrEvent`]s and keeps the senders for the two answers the user has to
//! give (check code, browser approval). The SDK transfers the cross-signing
//! keys and the backup key, so a QR sign-in comes out verified.
//!
//! SDK errors can carry received protocol messages (and with them secrets), so
//! they are never logged: only the resulting [`UserError`].

use std::sync::{Arc, Mutex};

use futures_util::{Stream, StreamExt};
use matrix_sdk::{
    Client,
    authentication::oauth::{
        ClientRegistrationData,
        qrcode::{
            CheckCodeSender, ContinuationMessageSender, DeviceAuthorizationOAuthError,
            DeviceCodeErrorResponseType, GeneratedQrProgress, GrantLoginProgress,
            LoginFailureReason, LoginProgress, QRCodeGrantLoginError, QRCodeLoginError,
            RequestTokenError, SecureChannelError,
        },
        registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
    },
    ruma::serde::Raw,
};
use url::Url;

use crate::{
    CoreError, Event, QrEvent, QrFlow, QrImage, QrStep, Text, UserError,
    backend::{EventSink, Task},
    error::http_error,
};

/// Shown to the OAuth server as the client's home page.
const CLIENT_URI: &str = "https://github.com/leotrax3d/Ferrolattice";

/// The answers the running flow waits for.
#[derive(Clone, Default)]
pub(crate) struct Controls(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    check_code: Option<CheckCodeSender>,
    approval: Option<ContinuationMessageSender>,
}

impl Controls {
    fn with(&self, f: impl FnOnce(&mut Inner)) {
        if let Ok(mut inner) = self.0.lock() {
            f(&mut inner);
        }
    }

    fn take(&self) -> Inner {
        self.0
            .lock()
            .map(|mut inner| std::mem::take(&mut *inner))
            .unwrap_or_default()
    }

    /// Forgets everything of the previous flow.
    pub(crate) fn clear(&self) {
        drop(self.take());
    }

    /// Sends the check code the user typed.
    pub(crate) fn submit_check_code(&self, code: u8) {
        let sender = self
            .0
            .lock()
            .ok()
            .and_then(|inner| inner.check_code.clone());
        if let Some(sender) = sender {
            tokio::spawn(async move {
                // An error means the flow ended meanwhile.
                let _ = sender.send(code).await;
            });
        }
    }

    /// Resumes the flow after the user approved the new device.
    pub(crate) fn confirm_approval(&self) {
        let sender = self.0.lock().ok().and_then(|inner| inner.approval.clone());
        if let Some(sender) = sender {
            tokio::spawn(async move {
                let _ = sender.confirm().await;
            });
        }
    }
}

fn emit(events: &EventSink, flow: QrFlow, step: QrStep) {
    events.emit(Event::Qr(QrEvent { flow, step }));
}

fn client_metadata() -> Result<Raw<ClientMetadata>, CoreError> {
    let client_uri = Url::parse(CLIENT_URI)
        .map_err(|error| CoreError::Io(std::io::Error::other(error.to_string())))?;
    let mut metadata = ClientMetadata::new(
        ApplicationType::Native,
        vec![OAuthGrantType::DeviceCode],
        Localized::new(client_uri, []),
    );
    metadata.client_name = Some(Localized::new("Ferrolattice".to_owned(), []));
    Ok(Raw::new(&metadata)?)
}

/// Signs `client` in by showing a QR code. Returns after the SDK stored the
/// session and imported the secrets.
pub(crate) async fn sign_in(
    client: &Client,
    events: &EventSink,
    controls: &Controls,
) -> Result<(), CoreError> {
    let oauth = client.oauth();
    if oauth.server_metadata().await.is_err() {
        return Err(UserError::QrUnsupported.into());
    }
    controls.clear();
    emit(events, QrFlow::SignIn, QrStep::Starting);
    let registration = ClientRegistrationData::new(client_metadata()?);
    let login = oauth.login_with_qr_code(Some(&registration)).generate();
    let observer = Task::spawn(forward_login(
        login.subscribe_to_progress(),
        events.clone(),
        controls.clone(),
    ));
    let result = login.await;
    drop(observer);
    result.map_err(|error| {
        let user_error = login_error(&error);
        tracing::warn!(?user_error, "QR sign-in failed");
        CoreError::User(user_error)
    })?;
    controls.clear();
    emit(events, QrFlow::SignIn, QrStep::Done);
    Ok(())
}

/// Lets a new device in through a QR code shown by this signed-in device.
pub(crate) async fn link_device(
    client: Client,
    events: EventSink,
    controls: Controls,
) -> Result<(), CoreError> {
    let oauth = client.oauth();
    if oauth.server_metadata().await.is_err() {
        return Err(UserError::QrUnsupported.into());
    }
    controls.clear();
    emit(&events, QrFlow::LinkDevice, QrStep::Starting);
    let grant = oauth.grant_login_with_qr_code().generate();
    let observer = Task::spawn(forward_grant(
        grant.subscribe_to_progress(),
        events.clone(),
        controls.clone(),
    ));
    let result = grant.await;
    drop(observer);
    controls.clear();
    result.map_err(|error| {
        let user_error = grant_error(&error);
        tracing::warn!(?user_error, "linking a device failed");
        CoreError::User(user_error)
    })?;
    emit(&events, QrFlow::LinkDevice, QrStep::Done);
    Ok(())
}

async fn forward_login(
    mut progress: impl Stream<Item = LoginProgress<GeneratedQrProgress>> + Unpin,
    events: EventSink,
    controls: Controls,
) {
    while let Some(state) = progress.next().await {
        let step = match state {
            LoginProgress::Starting => QrStep::Starting,
            LoginProgress::EstablishingSecureChannel(channel) => {
                match channel_step(channel, &controls) {
                    Some(step) => step,
                    None => continue,
                }
            }
            LoginProgress::WaitingForToken { user_code } => QrStep::WaitingForApproval {
                user_code: Text::new(user_code),
            },
            LoginProgress::SyncingSecrets => QrStep::SyncingSecrets,
            // Reported after the SDK finished everything.
            LoginProgress::Done => continue,
        };
        emit(&events, QrFlow::SignIn, step);
    }
}

async fn forward_grant(
    mut progress: impl Stream<Item = GrantLoginProgress<GeneratedQrProgress>> + Unpin,
    events: EventSink,
    controls: Controls,
) {
    while let Some(state) = progress.next().await {
        let step = match state {
            GrantLoginProgress::Starting => QrStep::Starting,
            GrantLoginProgress::EstablishingSecureChannel(channel) => {
                match channel_step(channel, &controls) {
                    Some(step) => step,
                    None => continue,
                }
            }
            GrantLoginProgress::WaitingForAuth {
                verification_uri,
                continuation_sender,
            } => {
                controls.with(|inner| inner.approval = Some(continuation_sender));
                let url = verification_uri.to_string();
                let to_open = url.clone();
                // Only web links, whatever the server sends. If opening
                // fails the UI still shows the link.
                if matches!(verification_uri.scheme(), "https" | "http") {
                    let _ = tokio::task::spawn_blocking(move || webbrowser::open(&to_open)).await;
                }
                QrStep::ApproveInBrowser {
                    url: Text::new(url),
                }
            }
            GrantLoginProgress::SyncingSecrets => QrStep::SyncingSecrets,
            GrantLoginProgress::Done => continue,
        };
        emit(&events, QrFlow::LinkDevice, step);
    }
}

fn channel_step(progress: GeneratedQrProgress, controls: &Controls) -> Option<QrStep> {
    match progress {
        GeneratedQrProgress::QrReady(data) => {
            let image = QrImage::encode(&data.to_bytes())?;
            Some(QrStep::ShowCode(image))
        }
        GeneratedQrProgress::QrScanned(sender) => {
            controls.with(|inner| inner.check_code = Some(sender));
            Some(QrStep::EnterCheckCode)
        }
    }
}

fn failure_reason(reason: &LoginFailureReason) -> UserError {
    match reason {
        LoginFailureReason::AuthorizationExpired => UserError::QrExpired,
        LoginFailureReason::UserCancelled => UserError::QrDeclined,
        LoginFailureReason::UnsupportedProtocol => UserError::QrUnsupported,
        _ => UserError::Unknown,
    }
}

fn channel_error(error: &SecureChannelError) -> UserError {
    match error {
        SecureChannelError::InvalidCheckCode => UserError::QrWrongCode,
        SecureChannelError::RendezvousChannel(error) => http_error(error),
        _ => UserError::Unknown,
    }
}

fn oauth_error(error: &DeviceAuthorizationOAuthError) -> UserError {
    match error {
        DeviceAuthorizationOAuthError::NoDeviceAuthorizationEndpoint => UserError::QrUnsupported,
        DeviceAuthorizationOAuthError::RequestToken(RequestTokenError::ServerResponse(
            response,
        )) => match response.error() {
            DeviceCodeErrorResponseType::AccessDenied => UserError::QrDeclined,
            DeviceCodeErrorResponseType::ExpiredToken => UserError::QrExpired,
            _ => UserError::Unknown,
        },
        _ => UserError::Unknown,
    }
}

fn login_error(error: &QRCodeLoginError) -> UserError {
    match error {
        QRCodeLoginError::OAuth(error) => oauth_error(error),
        QRCodeLoginError::LoginFailure { reason, .. } => failure_reason(reason),
        QRCodeLoginError::NotFound => UserError::QrExpired,
        QRCodeLoginError::SecureChannel(error) => channel_error(error),
        QRCodeLoginError::UserIdDiscovery(error) => http_error(error),
        QRCodeLoginError::SecretImport(_) => UserError::QrSecretsFailed,
        _ => UserError::Unknown,
    }
}

fn grant_error(error: &QRCodeGrantLoginError) -> UserError {
    match error {
        QRCodeGrantLoginError::MissingSecretsBackup(_) => UserError::QrNoBackup,
        QRCodeGrantLoginError::InvalidCheckCode => UserError::QrWrongCode,
        QRCodeGrantLoginError::NotFound => UserError::QrExpired,
        QRCodeGrantLoginError::UnsupportedProtocol(_)
        | QRCodeGrantLoginError::NoSupportedProtocols => UserError::QrUnsupported,
        QRCodeGrantLoginError::DeviceNotFound => UserError::QrDeclined,
        QRCodeGrantLoginError::SecureChannel(error) => channel_error(error),
        QRCodeGrantLoginError::LoginFailure { reason } => failure_reason(reason),
        _ => UserError::Unknown,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::cast_possible_truncation)]
mod tests {
    use super::*;

    #[test]
    fn login_errors_are_mapped_for_users() {
        assert_eq!(
            login_error(&QRCodeLoginError::NotFound),
            UserError::QrExpired
        );
        assert_eq!(
            login_error(&QRCodeLoginError::LoginFailure {
                reason: LoginFailureReason::UserCancelled,
                homeserver: None,
            }),
            UserError::QrDeclined
        );
        assert_eq!(
            login_error(&QRCodeLoginError::SecureChannel(
                SecureChannelError::InvalidCheckCode
            )),
            UserError::QrWrongCode
        );
        assert_eq!(
            login_error(&QRCodeLoginError::OAuth(
                DeviceAuthorizationOAuthError::NoDeviceAuthorizationEndpoint
            )),
            UserError::QrUnsupported
        );
    }

    #[test]
    fn grant_errors_are_mapped_for_users() {
        assert_eq!(
            grant_error(&QRCodeGrantLoginError::MissingSecretsBackup(None)),
            UserError::QrNoBackup
        );
        assert_eq!(
            grant_error(&QRCodeGrantLoginError::InvalidCheckCode),
            UserError::QrWrongCode
        );
        assert_eq!(
            grant_error(&QRCodeGrantLoginError::LoginFailure {
                reason: LoginFailureReason::AuthorizationExpired
            }),
            UserError::QrExpired
        );
    }

    #[test]
    fn registration_metadata_asks_for_the_device_grant() {
        let metadata = client_metadata().expect("valid metadata");
        assert!(metadata.json().get().contains("device_code"));
    }

    #[test]
    fn controls_without_a_flow_do_nothing() {
        let controls = Controls::default();
        controls.clear();
        assert!(controls.take().check_code.is_none());
    }
}

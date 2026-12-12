//! QR code sign-in and device linking (MSC4108, OAuth 2.0 device grant).
//!
//! Two flows share one protocol:
//! - [`QrFlow::SignIn`]: this device is new. Start with
//!   [`crate::Command::LoginQr`], show the code, let a signed-in device (e.g.
//!   a phone) scan it, then type in the check code it shows.
//! - [`QrFlow::LinkDevice`]: this device is signed in and lets another one in.
//!   Start with [`QrCommand::LinkDevice`]; the new device scans the code.
//!
//! Progress arrives as [`crate::Event::Qr`]. Neither the QR contents nor
//! check codes are ever logged: [`QrImage`] and [`QrStep`] hide them in `Debug`.

use std::fmt;

use crate::{Text, UserError};

/// A request of the QR flows after they were started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum QrCommand {
    /// Let a new device sign in with a QR code shown by this device. Needs a
    /// session and a server with [`crate::HomeserverInfo::supports_qr_login`].
    LinkDevice,
    /// The two-digit check code the other device shows
    /// ([`QrStep::EnterCheckCode`]).
    SubmitCheckCode {
        /// 0 to 99.
        code: u8,
    },
    /// The new login was approved in the browser ([`QrStep::ApproveInBrowser`]).
    ConfirmApproval,
    /// Abort the running flow, sign-in or linking.
    Cancel,
}

/// Which flow an event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrFlow {
    /// This device signs in.
    SignIn,
    /// This device lets another device in.
    LinkDevice,
}

/// Progress of a QR flow, in this order (some steps are flow specific).
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum QrStep {
    /// Contacting the server.
    Starting,
    /// Show this code to the other device.
    ShowCode(QrImage),
    /// The other device scanned the code: ask for the check code it shows
    /// and send it with [`QrCommand::SubmitCheckCode`].
    EnterCheckCode,
    /// Sign-in only: the other device must confirm the sign-in; it shows the
    /// same `user_code` (empty if the server did not provide one).
    WaitingForApproval {
        /// Code to compare with the other device.
        user_code: Text,
    },
    /// Linking only: open `url` in the browser, approve the new device there
    /// and then send [`QrCommand::ConfirmApproval`]. The backend already
    /// tries to open the browser.
    ApproveInBrowser {
        /// The approval page.
        url: Text,
    },
    /// Encryption keys are being transferred.
    SyncingSecrets,
    /// Finished. For sign-in a `Session` event follows.
    Done,
    /// The flow ended with an error.
    Failed(UserError),
}

impl fmt::Debug for QrStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str("Starting"),
            Self::ShowCode(_) => f.write_str("ShowCode(..)"),
            Self::EnterCheckCode => f.write_str("EnterCheckCode"),
            Self::WaitingForApproval { .. } => f.write_str("WaitingForApproval(..)"),
            Self::ApproveInBrowser { .. } => f.write_str("ApproveInBrowser(..)"),
            Self::SyncingSecrets => f.write_str("SyncingSecrets"),
            Self::Done => f.write_str("Done"),
            Self::Failed(error) => f.debug_tuple("Failed").field(error).finish(),
        }
    }
}

/// A progress event of a QR flow, sent as [`crate::Event::Qr`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrEvent {
    /// The flow it belongs to.
    pub flow: QrFlow,
    /// The new state.
    pub step: QrStep,
}

/// A QR code as a square of modules (without the white border around it).
#[derive(Clone, PartialEq, Eq)]
pub struct QrImage {
    /// Modules per side.
    pub size: u32,
    /// `size * size` modules, row by row; `true` is dark.
    pub modules: Vec<bool>,
}

impl QrImage {
    /// Encodes `data` (error correction M); `None` if it does not fit.
    #[must_use]
    pub fn encode(data: &[u8]) -> Option<Self> {
        use qrcode::{Color, EcLevel, QrCode};
        let code = QrCode::with_error_correction_level(data, EcLevel::M).ok()?;
        Some(Self {
            size: u32::try_from(code.width()).ok()?,
            modules: code
                .to_colors()
                .into_iter()
                .map(|c| c == Color::Dark)
                .collect(),
        })
    }
}

impl fmt::Debug for QrImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "QrImage({0}x{0}, hidden)", self.size)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::cast_possible_truncation)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_square_matrix() {
        let image = QrImage::encode(b"MATRIX test payload").expect("fits");
        assert_eq!(image.modules.len() as u32, image.size * image.size);
        assert!(image.modules.iter().any(|m| *m) && image.modules.iter().any(|m| !*m));
        // The finder pattern: dark top-left corner.
        assert!(image.modules[0]);
    }

    #[test]
    fn oversized_data_is_rejected() {
        assert!(QrImage::encode(&vec![7u8; 4000]).is_none());
    }

    #[test]
    fn debug_hides_contents() {
        let image = QrImage::encode(b"secret-bytes").expect("fits");
        let shown = format!("{:?} {:?}", image, QrStep::ShowCode(image.clone()));
        assert!(!shown.contains("true"));
        let step = QrStep::WaitingForApproval {
            user_code: Text::new("ABCD-1234"),
        };
        assert!(!format!("{step:?}").contains("ABCD"));
        let step = QrStep::ApproveInBrowser {
            url: Text::new("https://x.invalid/secret"),
        };
        assert!(!format!("{step:?}").contains("secret"));
    }
}

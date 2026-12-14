//! End-to-end encryption in the UI: feeds the Slint global `Security` from
//! `CryptoEvent`s and turns its callbacks into `CryptoCommand`s.
//!
//! The new recovery key is kept as a `Secret` (wiped on drop) only while its
//! dialog is open; the copy Slint needs for display is cleared on close.

use std::{collections::HashMap, rc::Rc};

use ferrolattice_core::{
    Command, CryptoCommand, CryptoEvent, CryptoFailure, DeviceInfo, EncryptionStatus,
    RecoveryStatus, Secret, SessionVerification, UserTrust, UserTrustInfo, VerificationCancel,
    VerificationPhase, VerificationUpdate,
};
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel};
use zeroize::Zeroizing;

use super::{Ui, with};
use crate::{
    DeviceRow, MainWindow, SasEmojiRow, Security, TimelineRow, convert::TimelineMeta, format,
};

/// Dialog numbers, see `Security.dialog` in `ui/security_state.slint`.
mod dialog {
    pub const NONE: i32 = 0;
    pub const VERIFY_SESSION: i32 = 1;
    pub const RECOVERY_INPUT: i32 = 2;
    pub const VERIFICATION: i32 = 3;
    pub const RECOVERY_KEY: i32 = 4;
    pub const PERSON: i32 = 6;
    pub const SETTINGS: i32 = 7;
    pub const PASSWORD: i32 = 8;
    pub const LINK_DEVICE: i32 = 9;
    pub const UTD: i32 = 5;
}

/// Encryption state the UI thread keeps besides the Slint global.
#[derive(Default)]
pub struct CryptoState {
    /// Trust per user ID.
    trust: HashMap<String, UserTrust>,
    status: EncryptionStatus,
    /// The verification shown in the dialog.
    flow: Option<String>,
    /// The person shown in the person dialog.
    person: Option<String>,
    /// The other person of the open direct chat.
    partner: Option<String>,
    /// The recovery key while its dialog is open.
    recovery_key: Option<Secret>,
    /// Devices waiting for the password to be signed out.
    sign_out: Vec<String>,
    devices: Vec<DeviceInfo>,
}

impl CryptoState {
    /// Sets the shield of a converted timeline row from the known trust.
    pub fn mark(
        &self,
        (mut row, meta): (TimelineRow, TimelineMeta),
    ) -> (TimelineRow, TimelineMeta) {
        if let Some((sender, _)) = &meta.message {
            row.sender_trust = row_trust(self.trust.get(sender).copied());
        }
        (row, meta)
    }
}

/// `TimelineRow.sender-trust`: 1 verified, 2 keys changed, else 0.
fn row_trust(trust: Option<UserTrust>) -> i32 {
    match trust {
        Some(UserTrust::Verified) => 1,
        Some(UserTrust::Changed) => 2,
        _ => 0,
    }
}

/// `Security.person-trust`: 0 unknown, 1 not verified, 2 verified, 3 changed.
fn person_trust(trust: Option<UserTrust>) -> i32 {
    match trust {
        Some(UserTrust::NotVerified) => 1,
        Some(UserTrust::Verified) => 2,
        Some(UserTrust::Changed) => 3,
        _ => 0,
    }
}

fn failure_code(failure: CryptoFailure) -> i32 {
    match failure {
        CryptoFailure::WrongRecoveryKey => 1,
        CryptoFailure::BackupExists => 3,
        CryptoFailure::VerificationFailed => 4,
        CryptoFailure::UserCannotBeVerified => 5,
        CryptoFailure::WrongPassword => 6,
        CryptoFailure::DeviceActionFailed => 7,
        CryptoFailure::Offline => 8,
        _ => 2,
    }
}

fn cancel_code(reason: VerificationCancel) -> i32 {
    match reason {
        VerificationCancel::ByUs => 1,
        VerificationCancel::ByThem => 2,
        VerificationCancel::Mismatch => 3,
        VerificationCancel::Timeout => 4,
        VerificationCancel::AcceptedElsewhere => 5,
        _ => 6,
    }
}

fn device_row(device: &DeviceInfo) -> DeviceRow {
    let last_seen = device.last_seen_ms.map_or_else(String::new, |ms| {
        match format::day_of(ms, format::today()) {
            format::Day::Today => format::clock(ms),
            _ => format::date(ms),
        }
    });
    DeviceRow {
        id: device.device_id.as_str().into(),
        name: device
            .display_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&device.device_id)
            .into(),
        last_seen: last_seen.into(),
        current: device.is_current,
        verified: device.is_verified,
    }
}

/// Installs the callbacks of the `Security` global.
pub fn install_callbacks(window: &MainWindow) {
    let sec = window.global::<Security>();
    sec.on_open_settings(|| {
        with(|ui| {
            ui.sec(|s| {
                s.set_failure(0);
                s.set_busy(false);
                s.set_dialog(dialog::SETTINGS);
            });
            ui.crypto_command(CryptoCommand::LoadDevices);
        });
    });
    sec.on_close_dialog(|| {
        with(Ui::close_security_dialog);
    });
    sec.on_verify_session(|| {
        with(|ui| ui.show_dialog(dialog::VERIFY_SESSION));
    });
    sec.on_show_recovery_input(|| {
        with(|ui| ui.show_dialog(dialog::RECOVERY_INPUT));
    });
    sec.on_verify_with_device(|| {
        with(|ui| {
            ui.crypto.flow = None;
            ui.sec(|s| {
                s.set_verify_self(true);
                s.set_verify_incoming(false);
                s.set_verify_name(SharedString::new());
                s.set_verify_phase(2);
            });
            ui.show_dialog(dialog::VERIFICATION);
            ui.crypto_command(CryptoCommand::VerifyThisSession);
        });
    });
    sec.on_enter_recovery_key(|key| {
        // The key is handed over as a `Secret`; the `SharedString` from the
        // text field is dropped right after and cleared in the UI.
        let key = Zeroizing::new(key.to_string());
        with(|ui| {
            ui.sec(|s| {
                s.set_failure(0);
                s.set_busy(true);
            });
            ui.crypto_command(CryptoCommand::EnterRecoveryKey {
                key: Secret::new(key.as_str()),
            });
        });
    });
    sec.on_accept_verification(|| {
        with(|ui| {
            if let Some(flow_id) = ui.crypto.flow.clone() {
                ui.sec(|s| s.set_verify_phase(2));
                ui.crypto_command(CryptoCommand::AcceptVerification { flow_id });
            }
        });
    });
    sec.on_confirm_emojis(|| {
        with(|ui| {
            if let Some(flow_id) = ui.crypto.flow.clone() {
                ui.sec(|s| s.set_verify_phase(4));
                ui.crypto_command(CryptoCommand::ConfirmEmojis { flow_id });
            }
        });
    });
    sec.on_emojis_differ(|| {
        with(|ui| {
            if let Some(flow_id) = ui.crypto.flow.clone() {
                ui.crypto_command(CryptoCommand::EmojisDontMatch { flow_id });
            }
        });
    });
    sec.on_cancel_verification(|| {
        with(|ui| {
            if let Some(flow_id) = ui.crypto.flow.take() {
                ui.crypto_command(CryptoCommand::CancelVerification { flow_id });
            }
            ui.show_dialog(dialog::NONE);
        });
    });
    install_settings_callbacks(&sec);
}

fn install_settings_callbacks(sec: &Security<'_>) {
    sec.on_enable_recovery(|| {
        with(|ui| {
            ui.sec(|s| {
                s.set_failure(0);
                s.set_busy(true);
            });
            ui.crypto_command(CryptoCommand::EnableRecovery);
        });
    });
    sec.on_reset_recovery_key(|| {
        with(|ui| {
            ui.sec(|s| {
                s.set_failure(0);
                s.set_busy(true);
            });
            ui.crypto_command(CryptoCommand::ResetRecoveryKey);
        });
    });
    #[cfg(not(target_os = "android"))]
    sec.on_save_recovery_key(|| {
        with(Ui::save_recovery_key);
    });
    sec.on_show_utd(|reason| {
        with(|ui| {
            ui.sec(|s| s.set_utd_reason(reason));
            ui.show_dialog(dialog::UTD);
        });
    });
    sec.on_person_clicked(|item_id| {
        with(|ui| ui.show_person(&item_id));
    });
    sec.on_verify_person(|| {
        with(|ui| {
            let Some(user_id) = ui.crypto.person.clone() else {
                return;
            };
            ui.crypto.flow = None;
            ui.sec(|s| {
                s.set_verify_name(s.get_person_name());
                s.set_verify_self(false);
                s.set_verify_incoming(false);
                s.set_verify_phase(2);
            });
            ui.show_dialog(dialog::VERIFICATION);
            ui.crypto_command(CryptoCommand::VerifyUser { user_id });
        });
    });
    sec.on_rename_device(|device_id, name| {
        with(|ui| {
            if !name.trim().is_empty() {
                ui.crypto_command(CryptoCommand::RenameDevice {
                    device_id: device_id.to_string(),
                    name: name.trim().to_owned(),
                });
            }
        });
    });
    sec.on_sign_out_device(|device_id| {
        with(|ui| ui.sign_out(vec![device_id.to_string()], None));
    });
    sec.on_sign_out_others(|| {
        with(|ui| {
            let others = ui
                .crypto
                .devices
                .iter()
                .filter(|d| !d.is_current)
                .map(|d| d.device_id.clone())
                .collect();
            ui.sign_out(others, None);
        });
    });
    sec.on_submit_password(|password| {
        let password = Secret::new(password.as_str());
        with(|ui| {
            let devices = ui.crypto.sign_out.clone();
            ui.sign_out(devices, Some(password));
        });
    });
}

impl Ui {
    fn sec(&self, f: impl FnOnce(&Security<'_>)) {
        if let Some(window) = self.window.upgrade() {
            f(&window.global::<Security>());
        }
    }

    fn crypto_command(&self, command: CryptoCommand) {
        self.send(Command::Crypto(command));
    }

    fn show_dialog(&self, number: i32) {
        self.sec(|s| {
            s.set_failure(0);
            s.set_busy(false);
            s.set_dialog(number);
        });
    }

    fn close_security_dialog(&mut self) {
        let mut current = 0;
        self.sec(|s| current = s.get_dialog());
        if current == dialog::RECOVERY_KEY {
            self.crypto.recovery_key = None;
            self.sec(|s| {
                s.set_recovery_key(SharedString::new());
                s.set_saved_path(SharedString::new());
                s.set_save_state(0);
            });
        }
        if current == dialog::LINK_DEVICE {
            self.qr_cancel();
        }
        self.show_dialog(dialog::NONE);
    }

    fn sign_out(&mut self, device_ids: Vec<String>, password: Option<Secret>) {
        if device_ids.is_empty() {
            return;
        }
        self.crypto.sign_out.clone_from(&device_ids);
        self.sec(|s| {
            s.set_failure(0);
            s.set_busy(true);
        });
        self.crypto_command(CryptoCommand::SignOutDevices {
            device_ids,
            password,
        });
    }

    fn show_person(&mut self, item_id: &str) {
        let mut picture = (slint::Image::default(), false, SharedString::new(), 0);
        let is_partner = item_id.is_empty();
        let (user_id, name) = if item_id.is_empty() {
            let Some(partner) = self.crypto.partner.clone() else {
                return;
            };
            let mut title = SharedString::new();
            self.app(|a| {
                title = a.get_room_title();
                picture = (
                    a.get_room_avatar(),
                    a.get_room_has_avatar(),
                    a.get_room_initials(),
                    a.get_room_color_index(),
                );
            });
            (partner, title.to_string())
        } else {
            let Some(index) = self.timeline.model.iter().position(|r| r.id == item_id) else {
                return;
            };
            let Some((sender, _)) = self
                .timeline
                .meta
                .get(index)
                .and_then(|m| m.message.clone())
            else {
                return;
            };
            let row = self.timeline.model.row_data(index);
            if let Some(row) = &row {
                picture = (
                    row.avatar.clone(),
                    row.has_avatar,
                    row.initials.clone(),
                    row.color_index,
                );
            }
            let name = row.map(|r| r.sender.to_string()).unwrap_or_default();
            (sender, name)
        };
        let trust = person_trust(self.crypto.trust.get(&user_id).copied());
        self.crypto.person = Some(user_id.clone());
        let ignored = self.is_ignored(&user_id);
        self.sec(|s| {
            s.set_person_name(name.into());
            s.set_person_id(user_id.into());
            s.set_person_trust(trust);
            s.set_person_avatar(picture.0.clone());
            s.set_person_has_avatar(picture.1);
            s.set_person_initials(picture.2.clone());
            s.set_person_color_index(picture.3);
            s.set_person_is_partner(is_partner);
            s.set_person_ignored(ignored);
        });
        self.show_dialog(dialog::PERSON);
    }

    /// Opens the native save dialog on its own thread (it blocks) and writes
    /// the key there.
    #[cfg(not(target_os = "android"))]
    fn save_recovery_key(&mut self) {
        let Some(key) = &self.crypto.recovery_key else {
            return;
        };
        let key = Zeroizing::new(format!("{}\n", key.expose()));
        let weak = self.window.clone();
        let spawned = std::thread::Builder::new()
            .name("ferrolattice-save-key".to_owned())
            .spawn(move || {
                let Some(path) = rfd::FileDialog::new()
                    .set_file_name("ferrolattice-recovery-key.txt")
                    .add_filter("Text", &["txt"])
                    .save_file()
                else {
                    return;
                };
                let result = write_key(&path, key.as_bytes());
                if let Err(error) = &result {
                    tracing::warn!(%error, "could not save the recovery key");
                }
                let shown = path.display().to_string();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        let s = window.global::<Security>();
                        s.set_save_state(if result.is_ok() { 1 } else { 2 });
                        s.set_saved_path(shown.into());
                    }
                });
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "could not open the save dialog");
            self.sec(|s| s.set_save_state(2));
        }
    }

    /// Forgets everything after logout.
    pub(super) fn reset_crypto(&mut self) {
        self.crypto = CryptoState::default();
        self.sec(|s| {
            s.set_dialog(dialog::NONE);
            s.set_session_state(0);
            s.set_recovery_state(0);
            s.set_banner_dismissed(false);
            s.set_recovery_key(SharedString::new());
            s.set_partner_id(SharedString::new());
            s.set_devices(ModelRc::default());
        });
    }

    pub(super) fn on_crypto(&mut self, event: CryptoEvent) {
        match event {
            CryptoEvent::Status(status) => self.on_crypto_status(status),
            CryptoEvent::Verification(update) => self.on_verification(&update),
            CryptoEvent::RecoveryKeyCreated(key) => {
                let shown: SharedString = key.expose().into();
                self.crypto.recovery_key = Some(key);
                self.sec(|s| {
                    s.set_recovery_key(shown);
                    s.set_save_state(0);
                    s.set_saved_path(SharedString::new());
                });
                self.show_dialog(dialog::RECOVERY_KEY);
            }
            CryptoEvent::RecoveryDone => self.show_dialog(dialog::NONE),
            CryptoEvent::Devices(devices) => {
                let rows: Vec<DeviceRow> = devices.iter().map(device_row).collect();
                self.crypto.devices = devices;
                self.sec(|s| s.set_devices(ModelRc::from(Rc::new(VecModel::from(rows)))));
            }
            CryptoEvent::DevicesSignedOut => {
                self.crypto.sign_out.clear();
                let mut current = 0;
                self.sec(|s| current = s.get_dialog());
                if current == dialog::PASSWORD {
                    self.show_dialog(dialog::SETTINGS);
                }
                self.sec(|s| s.set_busy(false));
            }
            CryptoEvent::PasswordRequired => self.show_dialog(dialog::PASSWORD),
            CryptoEvent::UserTrust(users) => self.on_user_trust(users),
            CryptoEvent::DirectChatPartner { room_id, partner } => {
                if self.open_room.as_deref() == Some(room_id.as_str()) {
                    let trust = row_trust(Some(partner.trust));
                    self.crypto
                        .trust
                        .insert(partner.user_id.clone(), partner.trust);
                    self.sec(|s| {
                        s.set_partner_id(partner.user_id.as_str().into());
                        s.set_partner_room(room_id.into());
                        s.set_partner_trust(trust);
                    });
                    self.crypto.partner = Some(partner.user_id);
                }
            }
            CryptoEvent::Failed(failure) => self.sec(|s| {
                s.set_busy(false);
                s.set_failure(failure_code(failure));
            }),
            _ => {}
        }
    }

    fn on_crypto_status(&mut self, status: EncryptionStatus) {
        self.crypto.status = status;
        self.sec(|s| {
            s.set_session_state(match status.session {
                SessionVerification::Verified => 1,
                SessionVerification::Unverified => 2,
                _ => 0,
            });
            s.set_recovery_state(match status.recovery {
                RecoveryStatus::Enabled => 1,
                RecoveryStatus::Disabled => 2,
                RecoveryStatus::Incomplete => 3,
                _ => 0,
            });
            s.set_backup_enabled(status.backup_enabled);
            s.set_has_other_devices(status.has_other_devices);
            // Confirmed meanwhile (e.g. on another device): close the question.
            if status.session == SessionVerification::Verified
                && s.get_dialog() == dialog::VERIFY_SESSION
            {
                s.set_dialog(dialog::NONE);
            }
        });
    }

    fn on_verification(&mut self, update: &VerificationUpdate) {
        let mut current = 0;
        let mut phase_now = 0;
        self.sec(|s| {
            current = s.get_dialog();
            phase_now = s.get_verify_phase();
        });
        // A request must never hide the only copy of a newly created key.
        if current == dialog::RECOVERY_KEY {
            return;
        }
        let shown = current == dialog::VERIFICATION;
        let ours = self.crypto.flow.as_deref() == Some(update.flow_id.as_str());
        let accept = if update.incoming {
            // A new request opens the dialog unless another one is running.
            ours || (update.phase == VerificationPhase::Requested
                && (!shown || phase_now >= 5 || self.crypto.flow.is_none() && phase_now != 2))
        } else {
            // Our own request (possibly sent again): follow the newest.
            shown && (ours || phase_now <= 2)
        };
        if !accept {
            return;
        }
        self.crypto.flow = Some(update.flow_id.clone());
        let name = if update.is_self_verification {
            update.other_device.clone().unwrap_or_default()
        } else {
            update.other_user.user_id.clone()
        };
        let (phase, emojis, cancel) = match &update.phase {
            VerificationPhase::Requested => (1, Vec::new(), 0),
            VerificationPhase::Emojis(emojis) => (
                3,
                emojis
                    .iter()
                    .map(|e| SasEmojiRow {
                        symbol: e.symbol.as_str().into(),
                        index: i32::from(e.index),
                    })
                    .collect(),
                0,
            ),
            VerificationPhase::Confirmed => (4, Vec::new(), 0),
            VerificationPhase::Done => (5, Vec::new(), 0),
            VerificationPhase::Cancelled(reason) => (6, Vec::new(), cancel_code(*reason)),
            _ => (2, Vec::new(), 0),
        };
        self.sec(|s| {
            s.set_verify_self(update.is_self_verification);
            s.set_verify_incoming(update.incoming);
            if !name.is_empty() {
                s.set_verify_name(name.into());
            }
            s.set_verify_phase(phase);
            s.set_cancel_reason(cancel);
            if phase == 3 {
                s.set_emojis(ModelRc::from(Rc::new(VecModel::from(emojis))));
            }
            s.set_busy(false);
            s.set_failure(0);
            s.set_dialog(dialog::VERIFICATION);
        });
        if phase >= 5 {
            self.crypto.flow = None;
        }
    }

    fn on_user_trust(&mut self, users: Vec<UserTrustInfo>) {
        let mut changed = HashMap::new();
        for user in users {
            if self.crypto.trust.get(&user.user_id) != Some(&user.trust) {
                changed.insert(user.user_id.clone(), user.trust);
            }
            self.crypto.trust.insert(user.user_id, user.trust);
        }
        if changed.is_empty() {
            return;
        }
        for (i, meta) in self.timeline.meta.iter().enumerate() {
            let Some((sender, _)) = &meta.message else {
                continue;
            };
            let Some(trust) = changed.get(sender) else {
                continue;
            };
            if let Some(mut row) = self.timeline.model.row_data(i) {
                let value = row_trust(Some(*trust));
                if row.sender_trust != value {
                    row.sender_trust = value;
                    self.timeline.model.set_row_data(i, row);
                }
            }
        }
        if let Some(person) = &self.crypto.person
            && let Some(trust) = changed.get(person)
        {
            let value = person_trust(Some(*trust));
            self.sec(|s| s.set_person_trust(value));
        }
        if let Some(partner) = &self.crypto.partner
            && let Some(trust) = changed.get(partner)
        {
            let value = row_trust(Some(*trust));
            self.sec(|s| s.set_partner_trust(value));
        }
    }
}

// Do not follow symlinks or overwrite a file with wider permissions.
#[cfg(not(target_os = "android"))]
fn write_key(path: &std::path::Path, key: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.write(true).create_new(true).open(path)?;
    file.write_all(key)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shields_only_for_verified_and_changed() {
        assert_eq!(row_trust(None), 0);
        assert_eq!(row_trust(Some(UserTrust::NotVerified)), 0);
        assert_eq!(row_trust(Some(UserTrust::Verified)), 1);
        assert_eq!(row_trust(Some(UserTrust::Changed)), 2);
        assert_eq!(person_trust(Some(UserTrust::Changed)), 3);
    }

    #[test]
    fn device_without_name_shows_its_id() {
        let row = device_row(&DeviceInfo {
            device_id: "ABCDEF".to_owned(),
            display_name: Some("  ".to_owned()),
            last_seen_ms: None,
            is_current: true,
            is_verified: false,
        });
        assert_eq!(row.name.as_str(), "ABCDEF");
        assert!(row.last_seen.is_empty());
    }

    #[test]
    fn failures_have_distinct_texts() {
        assert_eq!(failure_code(CryptoFailure::WrongRecoveryKey), 1);
        assert_eq!(failure_code(CryptoFailure::RecoveryFailed), 2);
        assert_eq!(failure_code(CryptoFailure::Offline), 8);
    }
}

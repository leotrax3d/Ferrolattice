//! QR code sign-in and "Link a new device": feeds the Slint global `Qr` from
//! `QrEvent`s and turns its callbacks into commands. Neither the code nor the
//! typed check code is kept or logged.

use ferrolattice_core::{Command, QrCommand, QrEvent, QrFlow, QrImage, QrStep};
use slint::{ComponentHandle as _, Rgba8Pixel, SharedPixelBuffer, SharedString};

use super::{Ui, with};
use crate::{AppState, MainWindow, Qr, Security, errors};

/// `Qr.flow` values.
const SIGN_IN: i32 = 1;
const LINK: i32 = 2;
/// `Security.dialog` of the "Link a new device" dialog.
const LINK_DIALOG: i32 = 9;
/// Pixels per module and quiet zone (in modules) of the rendered code.
const SCALE: u32 = 6;
const QUIET: u32 = 4;

pub fn install_callbacks(window: &MainWindow) {
    let qr = window.global::<Qr>();
    qr.on_start_sign_in(|server| {
        with(|ui| {
            ui.qr(|q| {
                q.set_flow(SIGN_IN);
                q.set_step(1);
                q.set_error(0);
                q.set_busy(false);
            });
            ui.app(|a| {
                a.set_login_busy(true);
                a.set_error_code(0);
            });
            ui.send(Command::LoginQr {
                server: server.trim().to_owned(),
            });
        });
    });
    qr.on_start_link(|| {
        with(|ui| {
            ui.qr(|q| {
                q.set_flow(LINK);
                q.set_step(1);
                q.set_error(0);
                q.set_busy(false);
            });
            if let Some(window) = ui.window.upgrade() {
                window.global::<Security>().set_dialog(LINK_DIALOG);
            }
            ui.send(Command::Qr(QrCommand::LinkDevice));
        });
    });
    qr.on_submit_code(|text| {
        with(|ui| {
            let digits = text.trim();
            match digits.parse::<u8>() {
                Ok(code) if code <= 99 && (1..=2).contains(&digits.len()) => {
                    ui.qr(|q| {
                        q.set_input_error(false);
                        q.set_busy(true);
                    });
                    ui.send(Command::Qr(QrCommand::SubmitCheckCode { code }));
                }
                _ => ui.qr(|q| q.set_input_error(true)),
            }
        });
    });
    qr.on_confirm_approval(|| {
        with(|ui| {
            ui.qr(|q| q.set_busy(true));
            ui.send(Command::Qr(QrCommand::ConfirmApproval));
        });
    });
    qr.on_cancel(|| {
        with(Ui::qr_cancel);
    });
}

impl Ui {
    pub(super) fn qr(&self, f: impl FnOnce(&Qr<'_>)) {
        if let Some(window) = self.window.upgrade() {
            f(&window.global::<Qr>());
        }
    }

    /// Ends the running flow (the user cancelled or closed its dialog).
    pub(super) fn qr_cancel(&mut self) {
        let mut flow = 0;
        self.qr(|q| flow = q.get_flow());
        if flow == 0 {
            return;
        }
        self.send(Command::Qr(QrCommand::Cancel));
        self.qr_reset();
        if flow == SIGN_IN {
            self.app(|a: &AppState<'_>| a.set_login_busy(false));
        }
    }

    /// Clears everything of the flow, including the code image.
    pub(super) fn qr_reset(&self) {
        self.qr(|q| {
            q.set_flow(0);
            q.set_step(0);
            q.set_code(slint::Image::default());
            q.set_user_code(SharedString::new());
            q.set_url(SharedString::new());
            q.set_error(0);
            q.set_busy(false);
            q.set_input_error(false);
        });
    }

    pub(super) fn on_qr(&mut self, event: QrEvent) {
        let wanted = match event.flow {
            QrFlow::SignIn => SIGN_IN,
            QrFlow::LinkDevice => LINK,
        };
        let mut current = 0;
        self.qr(|q| current = q.get_flow());
        // Late events of a flow the user already left.
        if current != wanted {
            return;
        }
        self.qr(|q| {
            q.set_busy(false);
            match event.step {
                QrStep::Starting => q.set_step(1),
                QrStep::ShowCode(image) => {
                    q.set_code(render(&image));
                    q.set_step(2);
                }
                QrStep::EnterCheckCode => q.set_step(3),
                QrStep::WaitingForApproval { user_code } => {
                    q.set_user_code(user_code.as_str().into());
                    q.set_step(4);
                }
                QrStep::ApproveInBrowser { url } => {
                    q.set_url(url.as_str().into());
                    q.set_step(5);
                }
                QrStep::SyncingSecrets => q.set_step(6),
                QrStep::Done => {
                    q.set_code(slint::Image::default());
                    q.set_step(7);
                }
                QrStep::Failed(error) => {
                    q.set_code(slint::Image::default());
                    q.set_error(errors::code(error));
                    q.set_step(8);
                }
                _ => {}
            }
        });
    }

    /// The sign-in ended (success or failure, the session events say which).
    pub(super) fn qr_sign_in_ended(&self) {
        let mut flow = 0;
        self.qr(|q| flow = q.get_flow());
        if flow == SIGN_IN {
            self.qr_reset();
        }
    }
}

/// Black modules on white with the quiet zone; scanners need dark on light,
/// so these two pixels deliberately ignore the theme.
fn render(image: &QrImage) -> slint::Image {
    let side = (image.size + 2 * QUIET) * SCALE;
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(side, side);
    let white = Rgba8Pixel::new(255, 255, 255, 255);
    let black = Rgba8Pixel::new(0, 0, 0, 255);
    let pixels = buffer.make_mut_slice();
    for y in 0..side {
        for x in 0..side {
            let (mx, my) = (x / SCALE, y / SCALE);
            let dark = mx >= QUIET
                && my >= QUIET
                && mx < QUIET + image.size
                && my < QUIET + image.size
                && image
                    .modules
                    .get(((my - QUIET) * image.size + (mx - QUIET)) as usize)
                    .copied()
                    .unwrap_or(false);
            pixels[(y * side + x) as usize] = if dark { black } else { white };
        }
    }
    slint::Image::from_rgba8(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_adds_a_white_border() {
        let code = QrImage::encode(b"test").expect("fits");
        let image = render(&code);
        let size = image.size();
        assert_eq!(size.width, (code.size + 2 * QUIET) * SCALE);
        let buffer = image.to_rgba8().expect("pixels");
        assert_eq!(buffer.as_slice()[0], Rgba8Pixel::new(255, 255, 255, 255));
        // First module of the finder pattern is black.
        let at = (QUIET * SCALE * size.width + QUIET * SCALE) as usize;
        assert_eq!(buffer.as_slice()[at], Rgba8Pixel::new(0, 0, 0, 255));
    }
}

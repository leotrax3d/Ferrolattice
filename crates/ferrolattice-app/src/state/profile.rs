//! Account settings use the same avatar cache as room and sender pictures.
use ferrolattice_core::{Command, ProfileAction, Text, UserError};
use slint::{Image, SharedString};

use super::{Ui, with};
use crate::{AppState, convert};

pub(super) fn install(app: &AppState<'_>) {
    app.on_save_name(|value| {
        let name = value.trim();
        if !name.is_empty() {
            with(|ui| ui.change_profile(ProfileAction::Rename(Text::new(name))));
        }
    });
    app.on_remove_picture(|| {
        with(|ui| ui.change_profile(ProfileAction::RemovePicture));
    });
    #[cfg(not(target_os = "android"))]
    app.on_choose_picture(|| {
        let Some(id) = with(|ui| ui.account.clone()).flatten() else {
            return;
        };
        super::media_actions::pick_in_background(
            move |ui, path| {
                if let Some(path) = path
                    && ui.account.as_ref() == Some(&id)
                {
                    ui.change_profile(ProfileAction::Picture(path));
                }
            },
            || {
                rfd::FileDialog::new()
                    .add_filter("PNG, JPEG, WebP", &["png", "jpg", "jpeg", "webp"])
                    .pick_file()
            },
        );
    });
}

impl Ui {
    pub(super) fn change_profile(&self, action: ProfileAction) {
        self.app(|a| {
            a.set_profile_busy(true);
            a.set_profile_failed(false);
        });
        self.send(Command::Profile(action));
    }

    pub(super) fn profile_result(
        &mut self,
        result: Result<(Option<Text>, Option<String>), UserError>,
    ) {
        let Some(user) = &self.account else { return };
        self.app(|a| {
            a.set_profile_busy(false);
            a.set_profile_failed(result.is_err());
        });
        let Ok((name, uri)) = result else { return };
        let local = user
            .trim_start_matches('@')
            .split(':')
            .next()
            .unwrap_or(user);
        let name = name.as_ref().map_or(local, Text::as_str);
        self.own_avatar = uri;
        let picture = self.avatars.get(self.own_avatar.as_deref());
        self.app(|a| {
            a.set_my_name(name.into());
            a.set_my_initials(convert::initials(name).into());
            a.set_has_picture(self.own_avatar.is_some());
            a.set_my_avatar(picture.clone().unwrap_or_default());
        });
    }

    pub(super) fn reset_profile(&mut self) {
        self.account = None;
        self.own_avatar = None;
        self.app(|a| {
            a.set_my_avatar(Image::default());
            a.set_my_name(SharedString::new());
            a.set_my_initials(SharedString::new());
            a.set_has_picture(false);
            a.set_profile_busy(false);
            a.set_profile_failed(false);
        });
    }
}

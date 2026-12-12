//! Window lifetime, tray and system notification policy on the Slint thread.
use std::{path::PathBuf, rc::Rc, time::Duration};

use ferrolattice_core::{Command, Text};
use slint::{
    CloseRequestResponse, ComponentHandle as _, Model as _, Timer, TimerMode,
    winit_030::WinitWindowAccessor as _,
};

use super::{Ui, with};
use crate::{
    AppState, MainWindow, Setup,
    instance::Instance,
    notifications::{self, Notifications},
    tray::{self, Tray},
};

#[allow(clippy::struct_excessive_bools)]
pub(super) struct Desktop {
    tray: Option<Tray>,
    notices: Notifications,
    german: bool,
    focused: bool,
    enabled: bool,
    preview: bool,
}

fn focused(window: &MainWindow) -> bool {
    window.window().is_visible()
        && !window.window().is_minimized()
        && window
            .window()
            .with_winit_window(slint::winit_030::winit::window::Window::has_focus)
            .unwrap_or(false)
}

fn reveal(window: &MainWindow) {
    if !window.window().is_visible() && window.show().is_err() {
        tracing::warn!("could not restore the window");
        return;
    }
    window.window().set_minimized(false);
    window
        .window()
        .with_winit_window(slint::winit_030::winit::window::Window::focus_window);
}

fn quit() {
    let _ = slint::quit_event_loop();
}

impl Desktop {
    fn new(setup: &Setup<'_>) -> Self {
        let tray = Tray::new(
            setup.get_tray_open().into(),
            setup.get_tray_dnd().into(),
            setup.get_tray_quit().into(),
        );
        let notices = Notifications::new();
        notices.set_labels(setup.get_open_chat().into(), setup.get_reply().into());
        Self {
            tray,
            notices,
            german: setup.get_german(),
            focused: false,
            enabled: setup.get_notifications(),
            preview: setup.get_preview(),
        }
    }

    fn available(&self) -> bool {
        self.tray.as_ref().is_some_and(Tray::available)
    }

    pub(super) fn clear(&mut self) {
        self.notices.clear();
        if let Some(tray) = &mut self.tray {
            tray.set_unread(0);
        }
    }

    fn update(&mut self, setup: &Setup<'_>) {
        if self.german != setup.get_german() {
            self.german = setup.get_german();
            self.notices
                .set_labels(setup.get_open_chat().into(), setup.get_reply().into());
            if let Some(tray) = &mut self.tray {
                tray.set_labels(
                    setup.get_tray_open().into(),
                    setup.get_tray_dnd().into(),
                    setup.get_tray_quit().into(),
                );
            }
        }
        let enabled = setup.get_notifications() && !setup.get_do_not_disturb();
        if (self.enabled && !enabled) || (self.preview && !setup.get_preview()) {
            self.notices.clear();
        }
        self.enabled = enabled;
        self.preview = setup.get_preview();
    }
}

pub fn install(
    window: &MainWindow,
    instance: Option<Rc<Instance>>,
    minimized: bool,
) -> Result<Timer, slint::PlatformError> {
    let setup = window.global::<Setup>();
    let desktop = Desktop::new(&setup);
    setup.set_tray_available(desktop.available());
    let start_hidden = minimized && setup.get_completed() && desktop.available();
    with(|ui| ui.desktop = Some(desktop));
    let weak = window.as_weak();
    window.window().on_close_requested(move || {
        let hide = weak.upgrade().is_some_and(|window| {
            let setup = window.global::<Setup>();
            setup.get_close_to_tray() && setup.get_tray_available()
        });
        if !hide {
            quit();
        }
        CloseRequestResponse::HideWindow
    });
    let timer = Timer::default();
    let weak = window.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
        let Some(window) = weak.upgrade() else { return };
        if instance.as_ref().is_some_and(|i| i.activation_requested()) {
            reveal(&window);
        }
        with(|ui| ui.poll_desktop(&window));
    });
    if !start_hidden {
        window.show()?;
    }
    Ok(timer)
}

impl Ui {
    pub(super) fn update_badge(&mut self) {
        if let Some(tray) = self.desktop.as_mut().and_then(|d| d.tray.as_mut()) {
            let count = self
                .rooms
                .model
                .iter()
                .filter(|r| !r.muted)
                .fold(0u32, |n, r| {
                    n.saturating_add(r.unread.max(0).cast_unsigned())
                });
            tray.set_unread(count);
        }
    }

    pub(super) fn notify(
        &mut self,
        room_id: String,
        sender: Text,
        body: Text,
        avatar: Option<PathBuf>,
        sound: bool,
        mentions_me: bool,
    ) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let setup = window.global::<Setup>();
        let app = window.global::<AppState>();
        if app.get_screen() != 2
            || !setup.get_notifications()
            || setup.get_do_not_disturb()
            || (self.open_room.as_ref() == Some(&room_id)
                && focused(&window)
                && app.get_at_bottom()
                && !setup.get_active())
        {
            return;
        }
        if let Some(desktop) = &mut self.desktop {
            let preview = if setup.get_preview() && !body.as_str().is_empty() {
                body.into_string()
            } else {
                setup.get_new_message().into()
            };
            desktop.notices.show(
                room_id,
                if mentions_me {
                    format!("{} · {}", setup.get_mention_alert(), sender.as_str())
                } else {
                    sender.into_string()
                },
                preview,
                avatar,
                sound && setup.get_sound(),
            );
        }
    }

    fn poll_desktop(&mut self, window: &MainWindow) {
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        let setup = window.global::<Setup>();
        let available = desktop.available();
        if setup.get_tray_available() != available {
            setup.set_tray_available(available);
            if !available {
                setup.set_do_not_disturb(false);
                if !window.window().is_visible() {
                    reveal(window);
                }
            }
        }
        if let Some(tray) = &mut desktop.tray {
            while let Some(action) = tray.poll() {
                match action {
                    tray::Action::Open => reveal(window),
                    tray::Action::Dnd(value) => setup.set_do_not_disturb(value),
                    tray::Action::Quit => {
                        quit();
                        return;
                    }
                }
            }
        }
        desktop.update(&setup);
        let app = window.global::<AppState>();
        let active = focused(window) && !setup.get_active();
        let gained_focus = active && !desktop.focused;
        desktop.focused = active;
        let action = desktop.notices.poll();
        if gained_focus && app.get_at_bottom() {
            self.mark_read();
        }
        if app.get_screen() != 2 {
            return;
        }
        match action {
            Some(notifications::Action::Open(id)) => {
                reveal(window);
                if setup.get_completed() {
                    setup.set_active(false);
                }
                if self.open_room.as_ref() != Some(&id) {
                    self.select_room(&id);
                }
            }
            Some(notifications::Action::Reply(room_id, body)) if !body.trim().is_empty() => {
                self.send(Command::QuickReply {
                    room_id,
                    body: Text::new(body),
                });
            }
            _ => {}
        }
    }

    pub(super) fn can_mark_read(&self) -> bool {
        self.desktop.is_none()
            || self
                .window
                .upgrade()
                .is_some_and(|w| focused(&w) && !w.global::<Setup>().get_active())
    }
}

pub fn shutdown() {
    with(|ui| {
        if let Some(mut desktop) = ui.desktop.take() {
            desktop.clear();
        }
    });
}

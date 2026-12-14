//! UI state and the glue between Slint and the backend.
//!
//! Everything here runs on the UI thread. Backend events arrive through the
//! bridge (`bridge.rs`) and end up in [`Ui::apply`]; user actions arrive
//! through the `AppState` callbacks installed by [`install`] and leave as
//! `Command`s. The lists are fed from `ListDiff`s (`lists.rs`).

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use ferrolattice_core::{
    BackendHandle, Command, Event, ListDiff, PaginationState, Secret, SessionState, SyncState,
    UserRef,
};
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, VecModel, Weak};

use crate::{
    AppState, MainWindow, ReaderChip, RoomRow, TimelineRow,
    convert::{self, Avatars, RoomMeta, TimelineMeta},
    errors,
    lists::{ListState, Touched},
};

mod chat_list;
mod composer_extras;
#[cfg(not(target_os = "android"))]
mod desktop;
mod links;
#[path = "media_actions.rs"]
mod media_actions;
mod people;
mod polls;
mod profile;
mod qr;
mod search;
mod security;
mod spaces;
mod threads;

#[cfg(not(target_os = "android"))]
pub use desktop::{install as install_desktop, shutdown as shutdown_desktop};

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Runs `f` with the UI state; `None` before `install` or during shutdown.
pub fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|cell| cell.borrow_mut().as_mut().map(f))
}

/// Do not send read receipts when another activity covers the conversation.
#[cfg(target_os = "android")]
pub fn android_event(event: &slint::android::android_activity::PollEvent<'_>) {
    use slint::android::android_activity::{MainEvent, PollEvent};
    let foreground = match event {
        PollEvent::Main(MainEvent::GainedFocus) => true,
        PollEvent::Main(MainEvent::LostFocus | MainEvent::Pause | MainEvent::Stop) => false,
        _ => return,
    };
    with(|ui| {
        ui.foreground = foreground;
        if foreground
            && ui
                .window
                .upgrade()
                .is_some_and(|w| w.global::<AppState>().get_at_bottom())
        {
            ui.mark_read();
        }
    });
}

/// Takes the backend handle out so `main` can shut it down.
pub fn take_backend() -> Option<BackendHandle> {
    with(|ui| {
        ui.draft_leave();
        ui.backend.take()
    })
    .flatten()
}

/// Older messages requested per back-pagination.
const PAGE: u16 = 40;
/// A "typing" notice is repeated at this interval while the user keeps typing.
const TYPING_REFRESH: Duration = Duration::from_secs(4);
/// How long an error banner stays.
const ERROR_SECONDS: u64 = 8;

pub struct Ui {
    window: Weak<MainWindow>,
    backend: Option<BackendHandle>,
    rooms: ListState<RoomRow, RoomMeta>,
    visible_rooms: Rc<VecModel<RoomRow>>,
    filter: chat_list::FilterSpec,
    /// Keep a manual unread marker on the currently displayed chat until re-entering it.
    pause_auto_read: bool,
    /// Keep a chat in its list position if it becomes read while it is displayed.
    hold_read_row: bool,
    timeline: ListState<TimelineRow, TimelineMeta>,
    avatars: Avatars,
    account: Option<String>,
    own_avatar: Option<String>,
    open_room: Option<String>,
    /// The open room has several people (shows senders and avatars).
    group: bool,
    pagination: PaginationState,
    typing_sent: Option<Instant>,
    error_timer: slint::Timer,
    crypto: security::CryptoState,
    media: media_actions::MediaState,
    #[cfg(not(target_os = "android"))]
    desktop: Option<desktop::Desktop>,
    #[cfg(target_os = "android")]
    foreground: bool,
    spaces: spaces::SpacesState,
    threads: threads::ThreadsState,
    people: people::PeopleState,
    search: search::SearchState,
    polls: polls::PollDraft,
}

/// Creates the state, hooks the models into the window and installs all
/// callbacks.
pub fn install(window: &MainWindow, backend: BackendHandle) {
    let rooms = ListState::<RoomRow, RoomMeta>::new();
    let visible_rooms = Rc::new(VecModel::default());
    let timeline = ListState::<TimelineRow, TimelineMeta>::new();

    let app = window.global::<AppState>();
    app.set_rooms(ModelRc::from(Rc::clone(&visible_rooms)));
    app.set_timeline(ModelRc::from(Rc::clone(&timeline.model)));

    let ui = Ui {
        window: window.as_weak(),
        backend: Some(backend),
        rooms,
        visible_rooms,
        filter: chat_list::FilterSpec::default(),
        pause_auto_read: false,
        hold_read_row: false,
        timeline,
        avatars: Avatars::default(),
        account: None,
        own_avatar: None,
        open_room: None,
        group: false,
        pagination: PaginationState::Idle,
        typing_sent: None,
        error_timer: slint::Timer::default(),
        crypto: security::CryptoState::default(),
        media: media_actions::MediaState::default(),
        #[cfg(not(target_os = "android"))]
        desktop: None,
        #[cfg(target_os = "android")]
        foreground: false,
        spaces: spaces::SpacesState::default(),
        threads: threads::ThreadsState::new(),
        people: people::PeopleState::default(),
        search: search::SearchState::default(),
        polls: polls::PollDraft::default(),
    };
    ui.people.attach(&window.global::<crate::People>());
    ui.spaces.attach(&app);
    ui.search.attach(&app);
    ui.threads.attach(&app);
    UI.with(|cell| *cell.borrow_mut() = Some(ui));
    install_callbacks(&app);
    #[cfg(feature = "calls")]
    install_calls(&app);
    install_login_callbacks(&app);
    profile::install(&app);
    chat_list::install_callbacks(&app);
    spaces::install_callbacks(&app);
    threads::install_callbacks(&app);
    search::install_callbacks(&app);
    polls::install_callbacks(&app);
    security::install_callbacks(window);
    qr::install_callbacks(window);
    people::install(window);
    media_actions::install(&app);
    #[cfg(not(target_os = "android"))]
    media_actions::install_drop(window);
}

#[cfg(feature = "calls")]
fn install_calls(app: &AppState<'_>) {
    app.set_calls_enabled(!ferrolattice_core::MOCK_BACKEND_ENABLED);
    app.on_start_call(|video| {
        with(|ui| {
            let Some(room_id) = ui.open_room.clone() else {
                return;
            };
            ui.app(|a| {
                if !a.get_call_active() && a.get_selected_room_id().as_str() == room_id {
                    a.set_call_failed(false);
                    a.set_ringing_id(SharedString::new());
                    a.set_call_active(true);
                    ui.send(Command::StartCall { room_id, video });
                }
            });
        });
    });
    app.on_decline_call(|room, event| {
        with(|ui| {
            ui.send(Command::DeclineCall {
                room_id: room.to_string(),
                event_id: event.to_string(),
            });
        });
    });
    app.on_end_call(|| {
        with(|ui| ui.send(Command::EndCall));
    });
}

fn install_callbacks(app: &AppState<'_>) {
    app.on_reached_bottom(|| {
        with(|ui| ui.mark_read());
    });
    app.on_room_clicked(|id| {
        with(|ui| ui.select_room(&id));
    });
    app.on_back(|| {
        with(Ui::close_room);
    });
    app.on_send(|text| {
        with(|ui| ui.send_text(&text));
    });
    app.on_typing(|typing| {
        with(|ui| ui.set_typing(typing));
    });
    app.on_retry(|txn| {
        with(|ui| {
            if let Some(room_id) = ui.open_room.clone() {
                ui.send(Command::RetrySend {
                    room_id,
                    transaction_id: txn.to_string(),
                });
            }
        });
    });
    app.on_load_older(|| {
        with(Ui::load_older);
    });
    app.on_accept_invite(|| {
        with(Ui::accept_invite);
    });
    app.on_decline_invite(|| {
        with(|ui| {
            if let Some(room_id) = ui.open_room.take().or_else(|| ui.selected_id()) {
                ui.send(Command::DeclineInvite { room_id });
            }
            ui.close_room();
        });
    });
    app.on_logout(|| {
        with(|ui| ui.send(Command::Logout));
    });
    app.on_toggle_mute(|| {
        with(Ui::toggle_mute);
    });
    app.on_open_settings(|| {
        let window = with(|ui| ui.window.upgrade()).flatten();
        if let Some(window) = window {
            window.global::<crate::Setup>().set_settings_open(true);
        }
    });
    app.on_leave_room(|id| {
        with(|ui| ui.leave_room(id.to_string()));
    });
    app.on_dismiss_error(|| {
        with(|ui| ui.app(|a| a.set_error_code(0)));
    });
}

fn install_login_callbacks(app: &AppState<'_>) {
    app.on_check_server(|server| {
        with(|ui| {
            let server = server.trim();
            if !server.is_empty() {
                ui.app(|a| {
                    a.set_server_checked(false);
                    a.set_server_checking(true);
                    a.set_server_error(0);
                });
                ui.send(Command::CheckHomeserver {
                    server: server.to_owned(),
                });
            }
        });
    });
    app.on_login_password(|server, user, password| {
        with(|ui| {
            ui.app(|a| {
                a.set_login_busy(true);
                a.set_error_code(0);
            });
            ui.send(Command::LoginPassword {
                server: server.trim().to_owned(),
                username: user.trim().to_owned(),
                password: Secret::new(password.to_string()),
            });
        });
    });
    app.on_login_browser(|server| {
        with(|ui| {
            ui.start_browser_auth(Command::LoginBrowser {
                server: server.trim().to_owned(),
                identity_provider: None,
            });
        });
    });
    app.on_register_browser(|server| {
        with(|ui| {
            ui.start_browser_auth(Command::RegisterBrowser {
                server: server.trim().to_owned(),
            });
        });
    });
    app.on_cancel_login(|| {
        with(|ui| {
            ui.send(Command::CancelLogin);
            ui.app(|a| {
                a.set_login_busy(false);
                a.set_browser_url(SharedString::new());
            });
        });
    });
}

impl Ui {
    fn app(&self, f: impl FnOnce(&AppState<'_>)) {
        if let Some(window) = self.window.upgrade() {
            f(&window.global::<AppState>());
        }
    }

    fn send(&self, command: Command) {
        if let Some(backend) = &self.backend
            && let Err(error) = backend.send(command)
        {
            tracing::warn!(%error, "could not send a command");
        }
    }

    fn app_homeserver_is(&self, server: &str) -> bool {
        self.window
            .upgrade()
            .is_some_and(|w| w.global::<AppState>().get_homeserver().trim() == server)
    }

    fn start_browser_auth(&self, command: Command) {
        self.app(|a| {
            a.set_login_busy(true);
            a.set_error_code(0);
            a.set_browser_url(SharedString::new());
        });
        self.send(command);
    }

    fn selected_id(&self) -> Option<String> {
        let window = self.window.upgrade()?;
        let id = window.global::<AppState>().get_selected_room_id();
        (!id.is_empty()).then(|| id.to_string())
    }

    // ---- user actions ----

    fn select_room(&mut self, id: &str) {
        let Some(row) = self.rooms.model.iter().find(|r| r.id == id) else {
            return;
        };
        self.draft_leave();
        self.people_room_changed();
        self.search_room_changed();
        self.stop_typing();
        self.pause_auto_read = false;
        self.hold_read_row = false;
        self.reset_media();
        self.timeline.clear();
        self.reset_threads();
        self.open_room = None;
        self.pagination = PaginationState::Idle;
        self.group = !row.direct;
        self.app(|a| {
            a.set_messages_below(0);
            a.set_at_bottom(true);
            a.set_open_token(a.get_open_token().wrapping_add(1));
            a.set_selected_room_id(id.into());
            a.set_chat_open(true);
            a.set_invite_open(row.invite);
            a.set_room_title(row.name.clone());
            a.set_room_initials(row.initials.clone());
            a.set_room_color_index(row.color_index);
            a.set_room_avatar(row.avatar.clone());
            a.set_room_has_avatar(row.has_avatar);
            a.set_call_available(false);
            a.set_room_direct(row.direct);
            a.set_room_muted(row.muted);
            a.set_invite_from(row.preview.clone());
            a.set_typing_count(0);
            a.set_loading_older(false);
            a.set_reached_start(false);
        });
        self.refresh_chat_list(true);
        if row.invite {
            self.send(Command::CloseRoom);
        } else {
            self.open_room = Some(id.to_owned());
            self.send(Command::OpenRoom {
                room_id: id.to_owned(),
            });
        }
        self.draft_restore();
    }

    fn close_room(&mut self) {
        self.draft_leave();
        self.people_room_changed();
        self.search_room_changed();
        self.stop_typing();
        self.hold_read_row = false;
        self.reset_media();
        self.open_room = None;
        self.timeline.clear();
        self.reset_threads();
        self.send(Command::CloseRoom);
        self.app(|a| {
            a.set_call_available(false);
            a.set_chat_open(false);
            a.set_invite_open(false);
            a.set_selected_room_id(SharedString::new());
            a.set_typing_count(0);
        });
        self.refresh_chat_list(true);
    }

    fn accept_invite(&mut self) {
        let Some(id) = self.selected_id() else {
            return;
        };
        self.send(Command::AcceptInvite {
            room_id: id.clone(),
        });
        self.app(|a| a.set_invite_open(false));
        self.timeline.clear();
        self.open_room = Some(id.clone());
        self.send(Command::OpenRoom { room_id: id });
        self.draft_restore();
    }

    fn send_text(&mut self, text: &str) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        if text.trim().is_empty() {
            return;
        }
        self.stop_typing();
        let editing = self.editing();
        let text = self.composer_sending(text);
        self.send_composed(room_id, text.trim());
        if editing {
            self.draft_restore();
        }
        // Your own message always scrolls into view.
        self.app(|a| a.set_scroll_token(a.get_scroll_token().wrapping_add(1)));
    }

    fn set_typing(&mut self, typing: bool) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        if typing {
            let due = self
                .typing_sent
                .is_none_or(|t| t.elapsed() >= TYPING_REFRESH);
            if due {
                self.typing_sent = Some(Instant::now());
                self.send(Command::SetTyping {
                    room_id,
                    typing: true,
                });
            }
        } else {
            self.stop_typing();
        }
    }

    fn stop_typing(&mut self) {
        if self.typing_sent.take().is_some()
            && let Some(room_id) = self.open_room.clone()
        {
            self.send(Command::SetTyping {
                room_id,
                typing: false,
            });
        }
    }

    fn load_older(&mut self) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        if self.pagination != PaginationState::Idle {
            return;
        }
        self.pagination = PaginationState::Loading;
        self.app(|a| a.set_loading_older(true));
        self.send(Command::PaginateBackwards {
            room_id,
            count: PAGE,
        });
    }

    fn toggle_mute(&mut self) {
        let Some(id) = self.selected_id() else {
            return;
        };
        let muted = !self.rooms.model.iter().any(|r| r.id == id && r.muted);
        self.app(|a| a.set_room_muted(muted));
        self.send(Command::SetMuted { room_id: id, muted });
    }

    fn leave_room(&mut self, room_id: String) {
        if self.selected_id().as_deref() == Some(&room_id) {
            self.close_room();
        }
        self.send(Command::LeaveRoom { room_id });
    }

    #[cfg(target_os = "android")]
    fn can_mark_read(&self) -> bool {
        self.window
            .upgrade()
            .is_some_and(|w| self.foreground && !w.global::<crate::Setup>().get_active())
    }

    fn mark_read(&self) {
        if self.pause_auto_read || !self.can_mark_read() {
            return;
        }
        if let Some(room_id) = self.open_room.clone() {
            self.send(Command::MarkAsRead { room_id });
        }
    }

    // ---- backend events ----

    #[allow(clippy::too_many_lines)]
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Ready => {
                if let Some(w) = self.window.upgrade() {
                    w.set_backend_ready(true);
                }
            }
            Event::Stopped => {
                if let Some(w) = self.window.upgrade() {
                    w.set_backend_ready(false);
                }
            }
            Event::Session(state) => self.on_session(state),
            Event::HomeserverChecked(info) => {
                self.app(|a| {
                    if a.get_homeserver().trim() == info.server {
                        a.set_server_checking(false);
                        a.set_server_checked(true);
                        a.set_supports_password(info.supports_password);
                        a.set_supports_browser(info.supports_oauth || info.supports_sso);
                        a.set_supports_registration(info.supports_registration);
                    }
                });
                if self.app_homeserver_is(&info.server) {
                    self.qr(|q| q.set_login_available(info.supports_qr_login));
                }
            }
            Event::HomeserverCheckFailed { server, error } => self.app(|a| {
                if a.get_homeserver().trim() == server {
                    a.set_server_checking(false);
                    a.set_server_checked(false);
                    a.set_server_error(errors::code(error));
                }
            }),
            Event::LoginInBrowser { url } => self.app(|a| a.set_browser_url(url.into())),
            Event::Sync(state) => {
                self.app(|a| a.set_offline(matches!(state, SyncState::Offline)));
                if matches!(state, SyncState::Offline) {
                    self.app(|a| a.set_rooms_loading(false));
                }
            }
            Event::RoomList(diffs) => {
                self.app(|a| a.set_rooms_loading(false));
                self.on_room_list(diffs);
            }
            Event::Timeline { room_id, diffs } => self.on_timeline(&room_id, diffs),
            Event::Pagination { room_id, state } => {
                if self.open_room.as_deref() == Some(&room_id) {
                    self.pagination = state;
                    if state != PaginationState::Loading {
                        self.resume_jump();
                    }
                    self.app(|a| {
                        a.set_loading_older(state == PaginationState::Loading);
                        a.set_reached_start(state == PaginationState::ReachedStart);
                    });
                }
            }
            Event::Typing { room_id, users } => {
                if self.open_room.as_deref() == Some(&room_id) {
                    self.on_typing(&users);
                }
            }
            #[cfg(feature = "calls")]
            Event::IncomingCall { room_id, event_id } => {
                if let Some(window) = self.window.upgrade()
                    && !window.global::<crate::Setup>().get_do_not_disturb()
                    && let Some(row) = self
                        .rooms
                        .model
                        .iter()
                        .find(|r| r.id.as_str() == room_id && !r.muted && !r.invite)
                {
                    let app = window.global::<AppState>();
                    if !app.get_call_active() {
                        app.set_ringing_room(row.id);
                        app.set_ringing_name(row.name);
                        app.set_ringing_id(event_id.into());
                    }
                }
            }
            #[cfg(feature = "calls")]
            Event::RingEnded { event_id } => self.app(|a| {
                if a.get_ringing_id().as_str() == event_id {
                    a.set_ringing_id(SharedString::new());
                }
            }),
            #[cfg(feature = "calls")]
            Event::CallAvailable { room_id, available }
                if self.open_room.as_ref() == Some(&room_id) =>
            {
                self.app(|a| a.set_call_available(available));
            }
            #[cfg(feature = "calls")]
            Event::CallEnded { failed } => self.app(|a| {
                a.set_call_active(false);
                a.set_call_failed(failed);
            }),
            Event::OwnProfile(result) => self.profile_result(result),
            Event::AvatarLoaded { mxc_uri, path } => self.on_avatar(&mxc_uri, &path),
            Event::Error(ferrolattice_core::UserError::BrowserUnavailable) => self.app(|a| {
                a.set_error_code(errors::code(
                    ferrolattice_core::UserError::BrowserUnavailable,
                ));
            }),
            #[cfg(not(target_os = "android"))]
            Event::Notification {
                room_id,
                sender,
                body,
                avatar,
                sound,
                mentions_me,
            } => self.notify(room_id, sender, body, avatar, sound, mentions_me),
            Event::Spaces(spaces) => self.on_spaces(spaces),
            Event::SpaceChildren {
                space_id,
                children,
                complete,
            } => self.on_space_children(&space_id, children, complete),
            Event::SpaceRoomJoined { room_id } => self.on_space_room_joined(&room_id),
            Event::ThreadTimeline {
                room_id,
                root_id,
                diffs,
            } => self.on_thread_timeline(&room_id, &root_id, diffs),
            Event::ThreadList { room_id, threads } => self.on_thread_list(&room_id, &threads),
            Event::Crypto(event) => self.on_crypto(event),
            Event::Qr(event) => self.on_qr(event),
            Event::MediaThumbnail { source, path } => self.on_media_thumbnail(&source, &path),
            Event::MediaFetched {
                item_id,
                purpose,
                path,
            } => self.on_media_fetched(&item_id, &purpose, path),
            Event::VoiceRecording { elapsed_ms, level } => {
                self.on_voice_recording(elapsed_ms, level);
            }
            Event::VoicePlayback {
                item_id,
                state,
                position_ms,
            } => self.on_voice_playback(&item_id, state, position_ms),
            Event::Chat(event) => self.on_chat_event(event),
            Event::Error(error) => {
                self.people_error(error);
                match error {
                    ferrolattice_core::UserError::JoinFailed => self.space_join_failed(),
                    ferrolattice_core::UserError::ThreadUnavailable => self.threads_failed(),
                    _ => {}
                }
                if matches!(error, ferrolattice_core::UserError::PaginationFailed) {
                    self.cancel_jump();
                }
                if media_actions::ends_recording(error) {
                    self.recording_failed();
                }
                self.on_error(errors::code(error));
            }
            // `Pong` only confirms the round trip; new events are ignored
            // until the UI handles them.
            _ => {}
        }
    }

    fn on_session(&mut self, state: SessionState) {
        match state {
            SessionState::LoggedOut => {
                self.app(|a| {
                    a.set_call_active(false);
                    a.set_call_failed(false);
                    a.set_call_available(false);
                });
                self.app(|a| {
                    a.set_ringing_id(SharedString::new());
                    a.set_ringing_name(SharedString::new());
                    a.set_ringing_room(SharedString::new());
                });
                self.qr_sign_in_ended();
                if let Some(window) = self.window.upgrade() {
                    let setup = window.global::<crate::Setup>();
                    if setup.get_active() && setup.get_step() > 1 {
                        setup.set_step(1);
                    }
                }
                self.reset_profile();
                self.people_logged_out();
                self.reset_crypto();
                self.reset_media();
                // Drop temporary clipboard files and saved paths between accounts.
                self.media = media_actions::MediaState::default();
                self.open_room = None;
                self.rooms.clear();
                self.filter = chat_list::FilterSpec::default();
                self.visible_rooms.clear();
                self.pause_auto_read = false;
                self.hold_read_row = false;
                #[cfg(not(target_os = "android"))]
                if let Some(desktop) = &mut self.desktop {
                    desktop.clear();
                }
                self.timeline.clear();
                self.reset_threads();
                self.reset_spaces();
                self.avatars.clear();
                self.app(|a| {
                    a.set_screen(1);
                    a.set_login_busy(false);
                    a.set_chat_open(false);
                    a.set_invite_open(false);
                    a.set_offline(false);
                    a.set_selected_room_id(SharedString::new());
                    a.set_search_text(SharedString::new());
                    a.set_focus_chat_search(false);
                    a.set_filter_index(0);
                    a.set_popup_menu(0);
                    a.set_popup_room(RoomRow::default());
                    a.set_leave_confirm_open(false);
                    a.set_leave_room_id(SharedString::new());
                    a.set_leave_room_name(SharedString::new());
                    a.set_browser_url(SharedString::new());
                });
            }
            SessionState::LoggingIn => self.app(|a| {
                a.set_screen(1);
                a.set_login_busy(true);
            }),
            SessionState::LoggedIn(info) => {
                self.qr_sign_in_ended();
                self.account = Some(info.user_id.clone());
                self.change_profile(ferrolattice_core::ProfileAction::Load);
                let name = info
                    .user_id
                    .trim_start_matches('@')
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                self.app(|a| {
                    a.set_my_initials(convert::initials(&name).into());
                    a.set_my_name(name.into());
                    a.set_login_busy(false);
                    a.set_error_code(0);
                    a.set_browser_url(SharedString::new());
                    a.set_rooms_loading(!ferrolattice_core::MOCK_BACKEND_ENABLED);
                    a.set_screen(2);
                });
            }
            // `Restoring` and future states: keep the start screen.
            _ => self.app(|a| a.set_screen(0)),
        }
    }

    fn on_error(&mut self, code: i32) {
        self.app(|a| {
            a.set_error_code(code);
            a.set_login_busy(false);
        });
        let weak = self.window.clone();
        self.error_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(ERROR_SECONDS),
            move || {
                if let Some(w) = weak.upgrade() {
                    let app = w.global::<AppState>();
                    // Login errors stay until the next attempt.
                    if app.get_screen() == 2 {
                        app.set_error_code(0);
                    }
                }
            },
        );
    }

    fn on_room_list(&mut self, diffs: Vec<ListDiff<ferrolattice_core::RoomSummary>>) {
        let previews_were_allowed = self.link_previews_allowed();
        let avatars = &mut self.avatars;
        let people = &mut self.people;
        let open = self.open_room.as_deref();
        for diff in diffs {
            self.rooms.apply(diff, |s| {
                people.links.note_room(&s.room_id, s.is_encrypted);
                let (mut row, meta) = convert::room_row(&s, avatars);
                people.extras.decorate(&mut row, open);
                (row, meta)
            });
        }
        if previews_were_allowed != self.link_previews_allowed() {
            self.refresh_link_previews();
        }
        self.open_pending_chat();
        self.refresh_chat_list(true);
        self.refresh_popup_room();
        // An open room that disappeared (declined elsewhere, left).
        if let Some(id) = self.selected_id()
            && !self.rooms.model.iter().any(|r| r.id == id)
        {
            self.close_room();
        }
        if let Some(id) = self.selected_id()
            && let Some(row) = self.rooms.model.iter().find(|r| r.id == id)
        {
            self.app(|a| a.set_room_muted(row.muted));
        }
        #[cfg(not(target_os = "android"))]
        self.update_badge();
        if !self.spaces.is_empty() {
            self.refresh_spaces();
        }
    }

    fn on_timeline(
        &mut self,
        room_id: &str,
        diffs: Vec<ListDiff<ferrolattice_core::TimelineItem>>,
    ) {
        if self.open_room.as_deref() != Some(room_id) {
            return;
        }
        let at_bottom = self
            .window
            .upgrade()
            .is_none_or(|w| w.global::<AppState>().get_at_bottom());
        let mut reset = false;
        let mut at_end = false;
        let mut incoming = 0i32;
        let mut thread_touched = false;
        let group = self.group;
        let links_allowed = self.link_previews_allowed();
        for diff in diffs {
            thread_touched |= threads::touches_thread(&diff);
            let before = self.timeline.meta.len();
            if !at_bottom {
                let received = |item: &ferrolattice_core::TimelineItem| matches!(&item.kind, ferrolattice_core::TimelineItemKind::Message(m) if !m.is_own);
                incoming = incoming.saturating_add(match &diff {
                    ListDiff::PushBack(item) => i32::from(received(item)),
                    ListDiff::Insert { index, value } if *index == before => {
                        i32::from(received(value))
                    }
                    ListDiff::Append(items) => {
                        i32::try_from(items.iter().filter(|item| received(item)).count())
                            .unwrap_or(i32::MAX)
                    }
                    _ => 0,
                });
            }
            reset |= matches!(diff, ListDiff::Reset(_));
            let avatars = &self.avatars;
            let crypto = &self.crypto;
            let links = &mut self.people.links;
            let touched = self.timeline.apply(diff, |i| {
                let (mut row, meta) = crypto.mark(convert::timeline_row(&i, group, avatars));
                links.decorate(&mut row, links_allowed);
                (row, meta)
            });
            if let Touched::Range(from, to) = touched {
                self.refresh_groups(from, to);
                at_end |= to + 1 >= before;
            }
        }
        if reset {
            self.refresh_groups(0, self.timeline.meta.len());
        }
        self.refresh_receipts();
        self.flush_link_requests();
        self.after_room_timeline(thread_touched);
        if reset || incoming > 0 {
            self.app(|a| {
                a.set_messages_below(if reset {
                    0
                } else {
                    a.get_messages_below().saturating_add(incoming)
                });
            });
        }
        if reset {
            // The chat stays hidden until it sits at the newest message.
            self.app(|a| a.set_open_token(a.get_open_token().wrapping_add(1)));
        }
        if reset || (at_bottom && at_end) {
            self.app(|a| a.set_scroll_token(a.get_scroll_token().wrapping_add(1)));
            self.mark_read();
        }
    }

    /// Recomputes `first-in-group` / `last-in-group` for items `from..=to`.
    fn refresh_groups(&mut self, from: usize, to: usize) {
        let len = self.timeline.meta.len();
        if len == 0 {
            return;
        }
        for i in from..=to.min(len - 1) {
            let Some((sender, outgoing)) = self.timeline.meta[i].message.clone() else {
                continue;
            };
            let same = |j: Option<usize>| {
                j.and_then(|j| self.timeline.meta.get(j))
                    .and_then(|m| m.message.as_ref())
                    .is_some_and(|(s, o)| *s == sender && *o == outgoing)
            };
            let first = !same(i.checked_sub(1));
            let last = !same(Some(i + 1));
            if let Some(mut row) = self.timeline.model.row_data(i)
                && (row.first_in_group != first || row.last_in_group != last)
            {
                row.first_in_group = first;
                row.last_in_group = last;
                self.timeline.model.set_row_data(i, row);
            }
        }
    }

    /// Read ticks and reader pictures from the read receipts: a message is
    /// read when anybody (but the sender) has a receipt on it or on a later
    /// message; in group chats the people whose receipt sits on a message
    /// are shown under it (three at most, then "+N").
    fn refresh_receipts(&mut self) {
        let own = self.account.clone().unwrap_or_default();
        let group = self.group;
        let plan = convert::plan_receipts(&self.timeline.meta, &own);
        for (i, receipt) in plan.into_iter().enumerate() {
            let Some(receipt) = receipt else { continue };
            let shown: Vec<(String, bool)> = if group {
                receipt
                    .readers
                    .iter()
                    .take(3)
                    .map(|user| (user.clone(), self.reader_image(user).is_some()))
                    .collect()
            } else {
                Vec::new()
            };
            let more = if group {
                i32::try_from(receipt.readers.len().saturating_sub(3)).unwrap_or(i32::MAX)
            } else {
                0
            };
            let meta = &self.timeline.meta[i];
            if meta.tick == receipt.tick && meta.readers_shown == shown && meta.readers_more == more
            {
                continue;
            }
            let Some(mut row) = self.timeline.model.row_data(i) else {
                continue;
            };
            row.send_state = receipt.tick;
            row.readers_more = more;
            let chips: Vec<ReaderChip> = shown
                .iter()
                .map(|(user, _)| self.reader_chip(user))
                .collect();
            row.readers = ModelRc::new(VecModel::from(chips));
            let meta = &mut self.timeline.meta[i];
            meta.tick = receipt.tick;
            meta.readers_more = more;
            meta.readers_shown = shown;
            self.timeline.model.set_row_data(i, row);
        }
    }

    /// The picture of a person from the latest message they sent here, else
    /// from the people lists.
    fn reader_image(&self, user_id: &str) -> Option<slint::Image> {
        self.reader_user(user_id)
            .and_then(|(_, url)| self.avatars.get(url.as_deref()))
    }

    /// Name and picture URL of a person.
    fn reader_user(&self, user_id: &str) -> Option<(String, Option<String>)> {
        let index = self.timeline.meta.iter().rposition(|m| {
            m.message
                .as_ref()
                .is_some_and(|(sender, _)| sender == user_id)
        });
        if let Some(index) = index {
            let name = self.timeline.model.row_data(index)?.sender.to_string();
            return Some((name, self.timeline.meta[index].avatar_url.clone()));
        }
        self.known_user(user_id)
            .map(|user| (convert::user_name(&user), user.avatar_url))
    }

    fn reader_chip(&self, user_id: &str) -> ReaderChip {
        let (name, url) = self.reader_user(user_id).unwrap_or_else(|| {
            (
                convert::user_name(&UserRef {
                    user_id: user_id.to_owned(),
                    display_name: None,
                    avatar_url: None,
                }),
                None,
            )
        });
        let image = self.avatars.get(url.as_deref());
        ReaderChip {
            initials: convert::initials(&name).into(),
            color_index: convert::color_index(user_id),
            has_avatar: image.is_some(),
            avatar: image.unwrap_or_default(),
            name: name.into(),
        }
    }

    fn on_typing(&self, users: &[UserRef]) {
        let names: Vec<String> = users.iter().take(2).map(convert::user_name).collect();
        let count = i32::try_from(users.len()).unwrap_or(i32::MAX);
        self.app(|a| {
            a.set_typing_names(names.join(", ").into());
            a.set_typing_count(count);
        });
    }

    fn on_avatar(&mut self, mxc: &str, path: &std::path::Path) {
        let Some(image) = self.avatars.insert(mxc, path) else {
            return;
        };
        if self.own_avatar.as_deref() == Some(mxc) {
            self.app(|a| a.set_my_avatar(image.clone()));
        }
        let selected = self.selected_id();
        for (i, meta) in self.rooms.meta.iter().enumerate() {
            if meta.avatar_url.as_deref() != Some(mxc) {
                continue;
            }
            let Some(mut row) = self.rooms.model.row_data(i) else {
                continue;
            };
            row.avatar = image.clone();
            row.has_avatar = true;
            let is_open = selected.as_deref() == Some(row.id.as_str());
            if let Some(index) = self
                .visible_rooms
                .iter()
                .position(|visible| visible.id == row.id)
            {
                self.visible_rooms.set_row_data(index, row.clone());
            }
            self.rooms.model.set_row_data(i, row);
            if is_open {
                self.app(|a| {
                    a.set_room_avatar(image.clone());
                    a.set_room_has_avatar(true);
                });
            }
        }
        for (i, meta) in self.timeline.meta.iter().enumerate() {
            if meta.avatar_url.as_deref() != Some(mxc) {
                continue;
            }
            if let Some(mut row) = self.timeline.model.row_data(i) {
                row.avatar = image.clone();
                row.has_avatar = true;
                self.timeline.model.set_row_data(i, row);
            }
        }
        self.refresh_receipts();
        self.thread_avatar_loaded(mxc, &image);
        self.people_avatar_loaded(mxc);
        self.refresh_space_avatars();
    }
}

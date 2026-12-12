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
use slint::{ComponentHandle as _, Model as _, ModelExt as _, ModelRc, SharedString, Weak};

use crate::{
    AppState, MainWindow, RoomRow, TimelineRow,
    convert::{self, Avatars, RoomMeta, TimelineMeta},
    errors,
    lists::{ListState, Touched},
};

mod composer_extras;
mod desktop;
mod links;
#[path = "media_actions.rs"]
mod media_actions;
mod people;
mod profile;
mod security;
mod spaces;
mod threads;
mod video;

pub use desktop::{install as install_desktop, shutdown as shutdown_desktop};

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Runs `f` with the UI state; `None` before `install` or during shutdown.
pub fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|cell| cell.borrow_mut().as_mut().map(f))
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

#[derive(Default)]
struct FilterSpec {
    mode: i32,
    /// Only chats of the selected space (`None`: all chats).
    space_rooms: Option<std::collections::HashSet<String>>,
    /// The words of the search text (folded, see `search.rs`).
    words: Vec<String>,
}

/// Does `room` pass the chips (all / unread / groups / direct) and the search?
fn passes_filter(room: &RoomRow, spec: &FilterSpec) -> bool {
    let pass = match spec.mode {
        1 => room.unread > 0,
        2 => !room.direct,
        3 => room.direct,
        _ => true,
    };
    pass && spec
        .space_rooms
        .as_ref()
        .is_none_or(|rooms| rooms.contains(room.id.as_str()))
        && crate::search::matches(&room.name, &spec.words)
}

pub struct Ui {
    window: Weak<MainWindow>,
    backend: Option<BackendHandle>,
    rooms: ListState<RoomRow, RoomMeta>,
    /// Re-evaluates the filter after the chips or the search text changed.
    refilter: Box<dyn Fn()>,
    filter: Rc<RefCell<FilterSpec>>,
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
    video: video::VideoState,
    desktop: Option<desktop::Desktop>,
    spaces: spaces::SpacesState,
    threads: threads::ThreadsState,
    people: people::PeopleState,
}

/// Creates the state, hooks the models into the window and installs all
/// callbacks.
pub fn install(window: &MainWindow, backend: BackendHandle) {
    let rooms = ListState::<RoomRow, RoomMeta>::new();
    let filter = Rc::new(RefCell::new(FilterSpec::default()));
    let spec = Rc::clone(&filter);
    let filtered = Rc::new(
        ModelRc::from(Rc::clone(&rooms.model))
            .filter(move |room: &RoomRow| passes_filter(room, &spec.borrow())),
    );
    let timeline = ListState::<TimelineRow, TimelineMeta>::new();

    let app = window.global::<AppState>();
    app.set_rooms(ModelRc::from(Rc::clone(&filtered)));
    app.set_timeline(ModelRc::from(Rc::clone(&timeline.model)));

    let ui = Ui {
        window: window.as_weak(),
        backend: Some(backend),
        rooms,
        refilter: Box::new(move || filtered.reset()),
        filter,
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
        video: video::VideoState::default(),
        desktop: None,
        spaces: spaces::SpacesState::default(),
        threads: threads::ThreadsState::new(),
        people: people::PeopleState::default(),
    };
    ui.people.attach(&window.global::<crate::People>());
    ui.spaces.attach(&app);
    ui.threads.attach(&app);
    UI.with(|cell| *cell.borrow_mut() = Some(ui));
    install_callbacks(&app);
    install_login_callbacks(&app);
    profile::install(&app);
    spaces::install_callbacks(&app);
    threads::install_callbacks(&app);
    security::install_callbacks(window);
    people::install(window);
    media_actions::install(&app);
    video::install(&app);
    media_actions::install_drop(window);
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
    app.on_filter_changed(|mode, query| {
        with(|ui| {
            {
                let mut spec = ui.filter.borrow_mut();
                spec.mode = mode;
                spec.words = crate::search::words(&query);
            }
            (ui.refilter)();
        });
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
    app.on_leave_room(|| {
        with(Ui::leave_room);
    });
    app.on_mark_room_read(|| {
        with(|ui| ui.mark_read());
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
        self.stop_typing();
        self.reset_media();
        self.timeline.clear();
        self.reset_threads();
        self.open_room = None;
        self.pagination = PaginationState::Idle;
        self.group = !row.direct;
        self.app(|a| {
            a.set_messages_below(0);
            a.set_at_bottom(true);
            a.set_selected_room_id(id.into());
            a.set_chat_open(true);
            a.set_invite_open(row.invite);
            a.set_room_title(row.name.clone());
            a.set_room_initials(row.initials.clone());
            a.set_room_color_index(row.color_index);
            a.set_room_avatar(row.avatar.clone());
            a.set_room_has_avatar(row.has_avatar);
            a.set_room_direct(row.direct);
            a.set_room_muted(row.muted);
            a.set_invite_from(row.preview.clone());
            a.set_typing_count(0);
            a.set_loading_older(false);
            a.set_reached_start(false);
        });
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
        self.stop_typing();
        self.reset_media();
        self.open_room = None;
        self.timeline.clear();
        self.reset_threads();
        self.send(Command::CloseRoom);
        self.app(|a| {
            a.set_chat_open(false);
            a.set_invite_open(false);
            a.set_selected_room_id(SharedString::new());
            a.set_typing_count(0);
        });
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

    fn leave_room(&mut self) {
        let Some(id) = self.selected_id() else {
            return;
        };
        self.close_room();
        self.send(Command::LeaveRoom { room_id: id });
    }

    fn mark_read(&self) {
        if !self.can_mark_read() {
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
            Event::HomeserverChecked(info) => self.app(|a| {
                if a.get_homeserver().trim() == info.server {
                    a.set_server_checking(false);
                    a.set_server_checked(true);
                    a.set_supports_password(info.supports_password);
                    a.set_supports_browser(info.supports_oauth || info.supports_sso);
                    a.set_supports_registration(info.supports_registration);
                }
            }),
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
            Event::OwnProfile(result) => self.profile_result(result),
            Event::AvatarLoaded { mxc_uri, path } => self.on_avatar(&mxc_uri, &path),
            Event::Error(ferrolattice_core::UserError::BrowserUnavailable) => self.app(|a| {
                a.set_error_code(errors::code(
                    ferrolattice_core::UserError::BrowserUnavailable,
                ));
            }),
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
                    a.set_browser_url(SharedString::new());
                });
            }
            SessionState::LoggingIn => self.app(|a| {
                a.set_screen(1);
                a.set_login_busy(true);
            }),
            SessionState::LoggedIn(info) => {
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
        self.thread_avatar_loaded(mxc, &image);
        self.people_avatar_loaded(mxc);
        self.refresh_space_avatars();
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    fn room(name: &str, unread: i32, direct: bool) -> RoomRow {
        RoomRow {
            name: name.into(),
            unread,
            direct,
            ..RoomRow::default()
        }
    }

    fn spec(mode: i32, query: &str) -> FilterSpec {
        FilterSpec {
            mode,
            words: crate::search::words(query),
            ..FilterSpec::default()
        }
    }

    #[test]
    fn search_filters_by_name() {
        let rooms = [
            room("Café Müller", 0, true),
            room("Family chat", 3, false),
            room("Book club", 0, false),
        ];
        let names = |spec: &FilterSpec| -> Vec<String> {
            rooms
                .iter()
                .filter(|r| passes_filter(r, spec))
                .map(|r| r.name.to_string())
                .collect()
        };
        assert_eq!(names(&spec(0, "")).len(), 3);
        assert_eq!(names(&spec(0, "MULLER")), ["Café Müller"]);
        assert_eq!(names(&spec(0, "cafe mul")), ["Café Müller"]);
        assert_eq!(names(&spec(0, "chat family")), ["Family chat"]);
        assert_eq!(names(&spec(1, "")), ["Family chat"]);
        assert_eq!(names(&spec(2, "club")), ["Book club"]);
        assert_eq!(names(&spec(3, "club")).len(), 0);
        assert_eq!(names(&spec(0, "zzz")).len(), 0);
    }
}

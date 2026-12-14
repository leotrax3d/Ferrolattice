//! People and chat management in the UI: the new chat / new group / invite
//! dialogs with the debounced user search, the chat info panel with its
//! members, moderation, blocked (ignored) users. Mentions, drafts and link
//! previews live in `composer_extras.rs` and `links.rs`.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use ferrolattice_core::{
    ChatCommand, ChatEvent, Command, Member, MemberRole, NewGroup, RoomDetails, Text, UserError,
    UserRef,
};
use slint::{ComponentHandle as _, Model as _, ModelRc, SharedString, Timer, TimerMode, VecModel};

use super::{Ui, composer_extras::ComposerExtras, links::Links, with};
use crate::{MainWindow, MemberRow, People, UserRow, convert};

/// The user directory is asked this long after the last key press.
const SEARCH_DELAY: Duration = Duration::from_millis(350);

#[derive(Default)]
pub struct PeopleState {
    results: Rc<VecModel<UserRow>>,
    picked_rows: Rc<VecModel<UserRow>>,
    /// The newest search results and the people picked for a group / invite.
    found: Vec<UserRef>,
    picked: Vec<UserRef>,
    query: String,
    search_timer: Timer,
    /// A chat that was just created or found: opened once it is in the list.
    pending_open: Option<String>,
    group_avatar: Option<PathBuf>,
    /// The chat whose info panel is open.
    info_room: Option<String>,
    info: Option<RoomDetails>,
    member_rows: Rc<VecModel<MemberRow>>,
    /// Members of `members_room` (info panel and @mentions).
    members: Vec<Member>,
    members_room: Option<String>,
    ignored_rows: Rc<VecModel<UserRow>>,
    ignored: Vec<UserRef>,
    ignored_ids: HashSet<String>,
    /// Known names of people, for the ignore list.
    names: HashMap<String, UserRef>,
    pub(super) extras: ComposerExtras,
    pub(super) links: Links,
}

impl PeopleState {
    /// Hooks the models into the window.
    pub fn attach(&self, people: &People<'_>) {
        people.set_results(ModelRc::from(Rc::clone(&self.results)));
        people.set_picked(ModelRc::from(Rc::clone(&self.picked_rows)));
        people.set_members(ModelRc::from(Rc::clone(&self.member_rows)));
        people.set_ignored(ModelRc::from(Rc::clone(&self.ignored_rows)));
        self.extras.attach(people);
    }

    pub(super) fn members_of(&self, room_id: &str) -> Option<&[Member]> {
        (self.members_room.as_deref() == Some(room_id)).then_some(self.members.as_slice())
    }
}

#[allow(clippy::too_many_lines)]
pub fn install(window: &MainWindow) {
    let people = window.global::<People>();
    people.on_open_dialog(|dialog| {
        with(|ui| ui.open_people_dialog(dialog));
    });
    people.on_close_dialog(|| {
        with(Ui::close_people_dialog);
    });
    people.on_search(|query| {
        with(|ui| ui.search_people(&query));
    });
    people.on_start_chat(|user_id| {
        with(|ui| ui.start_direct_chat(&user_id));
    });
    people.on_toggle_pick(|user_id| {
        with(|ui| ui.toggle_pick(&user_id));
    });
    #[cfg(not(target_os = "android"))]
    people.on_pick_group_avatar(|| {
        pick_image(Ui::group_avatar_picked);
    });
    people.on_create_group(|| {
        with(Ui::create_group);
    });
    people.on_invite_picked(|| {
        with(Ui::invite_picked);
    });
    people.on_open_info(|| {
        with(Ui::open_info);
    });
    people.on_close_info(|| {
        with(Ui::close_info);
    });
    people.on_rename(|name| {
        with(|ui| {
            let name = name.trim();
            if let (Some(room_id), false) = (ui.people.info_room.clone(), name.is_empty()) {
                ui.chat(ChatCommand::SetRoomName {
                    room_id,
                    name: name.to_owned(),
                });
            }
        });
    });
    people.on_set_topic(|topic| {
        with(|ui| {
            if let Some(room_id) = ui.people.info_room.clone() {
                ui.chat(ChatCommand::SetRoomTopic {
                    room_id,
                    topic: topic.trim().to_owned(),
                });
            }
        });
    });
    #[cfg(not(target_os = "android"))]
    people.on_change_avatar(|| {
        pick_image(|ui, path| {
            if let (Some(room_id), Some(path)) = (ui.people.info_room.clone(), path) {
                ui.chat(ChatCommand::SetRoomAvatar {
                    room_id,
                    path: Some(path),
                });
            }
        });
    });
    people.on_remove_avatar(|| {
        with(|ui| {
            if let Some(room_id) = ui.people.info_room.clone() {
                ui.chat(ChatCommand::SetRoomAvatar {
                    room_id,
                    path: None,
                });
            }
        });
    });
    people.on_ask(|kind, id, name| {
        with(|ui| {
            ui.people_global(|p| {
                p.set_confirm_id(id);
                p.set_confirm_name(name);
                p.set_confirm(kind);
            });
        });
    });
    people.on_confirm_accepted(|| {
        with(Ui::confirm_accepted);
    });
    people.on_set_role(|user_id, role| {
        with(|ui| {
            let role = match role {
                1 => MemberRole::Admin,
                2 => MemberRole::Moderator,
                _ => MemberRole::User,
            };
            if let Some(room_id) = ui.people.info_room.clone() {
                ui.chat(ChatCommand::SetMemberRole {
                    room_id,
                    user_id: user_id.to_string(),
                    role,
                });
            }
        });
    });
    people.on_unignore(|user_id| {
        with(|ui| {
            ui.chat(ChatCommand::UnignoreUser {
                user_id: user_id.to_string(),
            });
        });
    });
    people.on_message_member(|user_id| {
        with(|ui| {
            ui.close_info();
            ui.start_direct_chat(&user_id);
        });
    });
    people.on_open_link(|url| crate::platform::open_url(url.as_str()));
    super::composer_extras::install(&people);
}

/// Runs a file dialog for one picture on a helper thread.
#[cfg(not(target_os = "android"))]
fn pick_image(done: impl FnOnce(&mut Ui, Option<PathBuf>) + Send + 'static) {
    let Some(filter_name) = with(|ui| {
        ui.window
            .upgrade()
            .map(|w| w.global::<People>().get_image_filter_name().to_string())
    })
    .flatten() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("ferrolattice-dialog".to_owned())
        .spawn(move || {
            let path = rfd::FileDialog::new()
                .set_title("Ferrolattice")
                .add_filter(filter_name, &["png", "jpg", "jpeg", "webp", "gif"])
                .pick_file();
            let _ = slint::invoke_from_event_loop(move || {
                with(|ui| done(ui, path));
            });
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not open a dialog");
    }
}

pub(super) fn user_row(user: &UserRef, avatars: &convert::Avatars, selected: bool) -> UserRow {
    let name = convert::user_name(user);
    let image = avatars.get(user.avatar_url.as_deref());
    UserRow {
        id: user.user_id.as_str().into(),
        initials: convert::initials(&name).into(),
        color_index: convert::color_index(&user.user_id),
        name: name.into(),
        has_avatar: image.is_some(),
        avatar: image.unwrap_or_default(),
        selected,
    }
}

fn role_code(role: MemberRole) -> i32 {
    match role {
        MemberRole::Creator => 0,
        MemberRole::Admin => 1,
        MemberRole::Moderator => 2,
        _ => 3,
    }
}

impl Ui {
    pub(super) fn people_global(&self, f: impl FnOnce(&People<'_>)) {
        if let Some(window) = self.window.upgrade() {
            f(&window.global::<People>());
        }
    }

    pub(super) fn chat(&self, command: ChatCommand) {
        self.send(Command::Chat(command));
    }

    // ---- dialogs ----

    fn open_people_dialog(&mut self, dialog: i32) {
        // Going from "new chat" to "new group" keeps the search; a fresh
        // dialog starts empty.
        let fresh = self.window.upgrade().is_none_or(|w| {
            let current = w.global::<People>().get_dialog();
            current == 0 || (dialog == 4 && current != 4)
        });
        if fresh || dialog == 1 {
            self.people.picked.clear();
            self.people.group_avatar = None;
            self.people_global(|p| {
                p.set_group_name(SharedString::new());
                p.set_group_topic(SharedString::new());
                p.set_group_encrypted(true);
                p.set_group_avatar(slint::Image::default());
                p.set_group_has_avatar(false);
            });
        }
        if fresh {
            self.people.query.clear();
            self.people.found.clear();
        }
        self.people_global(|p| {
            p.set_busy(false);
            p.set_invite_failed(SharedString::new());
            p.set_query(self.people.query.as_str().into());
            p.set_dialog(dialog);
        });
        self.refresh_people_rows();
    }

    fn close_people_dialog(&mut self) {
        self.people.search_timer.stop();
        self.people.query.clear();
        self.people.found.clear();
        self.people.picked.clear();
        self.people.group_avatar = None;
        self.refresh_people_rows();
        self.people_global(|p| {
            p.set_dialog(0);
            p.set_busy(false);
            p.set_searching(false);
            p.set_query(SharedString::new());
            p.set_group_avatar(slint::Image::default());
            p.set_group_has_avatar(false);
        });
    }

    fn search_people(&mut self, query: &str) {
        query.trim().clone_into(&mut self.people.query);
        if self.people.query.is_empty() {
            self.people.search_timer.stop();
            self.people.found.clear();
            self.refresh_people_rows();
            self.people_global(|p| p.set_searching(false));
            return;
        }
        self.people_global(|p| p.set_searching(true));
        self.people
            .search_timer
            .start(TimerMode::SingleShot, SEARCH_DELAY, || {
                with(|ui| {
                    let query = Text::new(ui.people.query.as_str());
                    ui.chat(ChatCommand::SearchUsers { query });
                });
            });
    }

    fn refresh_people_rows(&self) {
        let picked: HashSet<&str> = self
            .people
            .picked
            .iter()
            .map(|u| u.user_id.as_str())
            .collect();
        let rows: Vec<UserRow> = self
            .people
            .found
            .iter()
            .map(|u| user_row(u, &self.avatars, picked.contains(u.user_id.as_str())))
            .collect();
        self.people.results.set_vec(rows);
        let rows: Vec<UserRow> = self
            .people
            .picked
            .iter()
            .map(|u| user_row(u, &self.avatars, true))
            .collect();
        self.people.picked_rows.set_vec(rows);
    }

    fn toggle_pick(&mut self, user_id: &str) {
        if let Some(index) = self.people.picked.iter().position(|u| u.user_id == user_id) {
            self.people.picked.remove(index);
        } else if let Some(user) = self.people.found.iter().find(|u| u.user_id == user_id) {
            self.people.picked.push(user.clone());
        }
        self.refresh_people_rows();
    }

    pub(super) fn is_ignored(&self, user_id: &str) -> bool {
        self.people.ignored_ids.contains(user_id)
    }

    /// A person seen in a member list or search result.
    pub(super) fn known_user(&self, user_id: &str) -> Option<UserRef> {
        self.people.names.get(user_id).cloned()
    }

    fn start_direct_chat(&mut self, user_id: &str) {
        self.people_global(|p| p.set_busy(true));
        self.chat(ChatCommand::StartDirectChat {
            user_id: user_id.to_owned(),
        });
    }

    #[cfg(not(target_os = "android"))]
    fn group_avatar_picked(&mut self, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        let image = crate::platform::preview(&path, 256).map(slint::Image::from_rgba8);
        self.people_global(|p| {
            p.set_group_has_avatar(image.is_some());
            p.set_group_avatar(image.clone().unwrap_or_default());
        });
        self.people.group_avatar = image.is_some().then_some(path);
    }

    fn create_group(&mut self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let people = window.global::<People>();
        let name = people.get_group_name().trim().to_owned();
        if name.is_empty() || people.get_busy() {
            return;
        }
        let topic = people.get_group_topic().trim().to_owned();
        people.set_busy(true);
        self.chat(ChatCommand::CreateGroup(NewGroup {
            name,
            topic: (!topic.is_empty()).then_some(topic),
            avatar: self.people.group_avatar.clone(),
            encrypted: people.get_group_encrypted(),
            invite: self
                .people
                .picked
                .iter()
                .map(|u| u.user_id.clone())
                .collect(),
        }));
    }

    fn invite_picked(&mut self) {
        let Some(room_id) = self.selected_id() else {
            return;
        };
        if self.people.picked.is_empty() {
            return;
        }
        self.people_global(|p| {
            p.set_busy(true);
            p.set_invite_failed(SharedString::new());
        });
        self.chat(ChatCommand::InviteUsers {
            room_id,
            user_ids: self
                .people
                .picked
                .iter()
                .map(|u| u.user_id.clone())
                .collect(),
        });
    }

    // ---- chat info ----

    fn open_info(&mut self) {
        let Some(room_id) = self.selected_id() else {
            return;
        };
        if self.open_room.as_deref() != Some(room_id.as_str()) {
            // Invites have no details to show yet.
            return;
        }
        self.people.info_room = Some(room_id.clone());
        self.people.info = None;
        self.app(|a| {
            let title = a.get_room_title();
            let initials = a.get_room_initials();
            let color = a.get_room_color_index();
            let avatar = a.get_room_avatar();
            let has_avatar = a.get_room_has_avatar();
            let direct = a.get_room_direct();
            self.people_global(|p| {
                p.set_info_name(title);
                p.set_info_topic(SharedString::new());
                p.set_info_initials(initials);
                p.set_info_color_index(color);
                p.set_info_avatar(avatar);
                p.set_info_has_avatar(has_avatar);
                p.set_info_direct(direct);
                p.set_info_direct_id(SharedString::new());
                p.set_info_can_rename(false);
                p.set_info_can_topic(false);
                p.set_info_can_avatar(false);
                p.set_info_can_invite(false);
                p.set_info_loading(true);
                p.set_members_loading(true);
                p.set_confirm(0);
                p.set_info_open(true);
            });
        });
        if self.people.members_room.as_deref() == Some(room_id.as_str()) {
            self.refresh_member_rows();
        } else {
            self.people.member_rows.set_vec(Vec::new());
        }
        self.chat(ChatCommand::LoadRoomInfo {
            room_id: room_id.clone(),
        });
        self.chat(ChatCommand::LoadMembers { room_id });
    }

    pub(super) fn close_info(&mut self) {
        self.people.info_room = None;
        self.people.info = None;
        self.people_global(|p| {
            p.set_info_open(false);
            p.set_confirm(0);
        });
    }

    fn confirm_accepted(&mut self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let people = window.global::<People>();
        let kind = people.get_confirm();
        let user_id = people.get_confirm_id().to_string();
        people.set_confirm(0);
        let room_id = self.people.info_room.clone();
        match (kind, room_id) {
            (1, Some(room_id)) => {
                self.close_info();
                self.chat(ChatCommand::LeaveRoom { room_id });
            }
            (2, Some(room_id)) => self.chat(ChatCommand::KickUser { room_id, user_id }),
            (3, Some(room_id)) => self.chat(ChatCommand::BanUser { room_id, user_id }),
            (4, _) => self.chat(ChatCommand::IgnoreUser { user_id }),
            _ => {}
        }
    }

    fn show_info(&mut self, details: RoomDetails) {
        if self.people.info_room.as_deref() != Some(details.room_id.as_str()) {
            return;
        }
        let image = self.avatars.resolve(
            details.avatar_url.as_deref(),
            details.avatar_path.as_deref(),
        );
        let direct_id = details
            .direct_user
            .as_ref()
            .map(|u| u.user_id.clone())
            .unwrap_or_default();
        if let Some(user) = &details.direct_user {
            self.people.names.insert(user.user_id.clone(), user.clone());
        }
        let ignored = self.people.ignored_ids.contains(&direct_id);
        self.people_global(|p| {
            p.set_info_name(details.name.as_str().into());
            p.set_info_initials(convert::initials(&details.name).into());
            p.set_info_color_index(convert::color_index(&details.room_id));
            p.set_info_topic(details.topic.clone().unwrap_or_default().into());
            p.set_info_has_avatar(image.is_some());
            p.set_info_avatar(image.unwrap_or_default());
            p.set_info_encrypted(details.is_encrypted);
            p.set_info_direct(details.is_direct);
            p.set_info_direct_id(direct_id.as_str().into());
            p.set_info_direct_ignored(ignored);
            p.set_info_member_count(i32::try_from(details.member_count).unwrap_or(i32::MAX));
            p.set_info_own_role(role_code(details.own_role));
            p.set_info_can_rename(details.can_rename);
            p.set_info_can_topic(details.can_change_topic);
            p.set_info_can_avatar(details.can_change_avatar);
            p.set_info_can_invite(details.can_invite);
            p.set_info_loading(false);
        });
        self.people.info = Some(details);
    }

    fn refresh_member_rows(&self) {
        let rows: Vec<MemberRow> = self
            .people
            .members
            .iter()
            .map(|m| self.member_row(m))
            .collect();
        self.people.member_rows.set_vec(rows);
    }

    fn member_row(&self, member: &Member) -> MemberRow {
        let user = user_row(&member.user, &self.avatars, false);
        MemberRow {
            id: user.id,
            name: user.name,
            initials: user.initials,
            color_index: user.color_index,
            avatar: user.avatar,
            has_avatar: user.has_avatar,
            role: role_code(member.role),
            invited: member.invited,
            own: member.is_own,
            can_kick: member.can_kick,
            can_ban: member.can_ban,
            can_change_role: member.can_change_role,
            ignored: self.people.ignored_ids.contains(&member.user.user_id),
        }
    }

    fn show_ignored(&mut self, users: Vec<UserRef>) {
        self.people.ignored_ids = users.iter().map(|u| u.user_id.clone()).collect();
        self.people.ignored = users
            .into_iter()
            .map(|u| self.people.names.get(&u.user_id).cloned().unwrap_or(u))
            .collect();
        let rows: Vec<UserRow> = self
            .people
            .ignored
            .iter()
            .map(|u| user_row(u, &self.avatars, false))
            .collect();
        self.people.ignored_rows.set_vec(rows);
        if self.people.info_room.is_some() {
            self.refresh_member_rows();
            let direct = self
                .people
                .info
                .as_ref()
                .and_then(|d| d.direct_user.clone());
            let ignored = direct.is_some_and(|u| self.people.ignored_ids.contains(&u.user_id));
            self.people_global(|p| p.set_info_direct_ignored(ignored));
        }
    }

    /// Opens a chat that was just created or found, as soon as it is listed.
    pub(super) fn open_pending_chat(&mut self) {
        let Some(room_id) = self.people.pending_open.clone() else {
            return;
        };
        if self.rooms.model.iter().any(|r| r.id == room_id.as_str()) {
            self.people.pending_open = None;
            self.select_room(&room_id);
        }
    }

    // ---- events ----

    pub(super) fn on_chat_event(&mut self, event: ChatEvent) {
        match event {
            ChatEvent::MessageSearch {
                room_id,
                query,
                hits,
                local_only,
            } => self.on_message_search(&room_id, &query, hits, local_only),
            ChatEvent::EventLoaded {
                room_id,
                event_id,
                found,
            } => self.on_event_loaded(&room_id, &event_id, found),
            ChatEvent::UserSearch { query, users } => {
                if query.as_str() != self.people.query {
                    return;
                }
                for user in &users {
                    self.people.names.insert(user.user_id.clone(), user.clone());
                }
                self.people.found = users;
                self.refresh_people_rows();
                self.people_global(|p| p.set_searching(false));
            }
            ChatEvent::ChatReady { room_id, .. } => {
                self.close_people_dialog();
                self.people.pending_open = Some(room_id);
                self.open_pending_chat();
            }
            ChatEvent::Invited { room_id, failed } => {
                if self.selected_id().as_deref() != Some(room_id.as_str()) {
                    return;
                }
                if failed.is_empty() {
                    self.close_people_dialog();
                } else {
                    let names: Vec<String> = failed
                        .iter()
                        .map(|id| {
                            self.people
                                .names
                                .get(id)
                                .map_or_else(|| id.clone(), convert::user_name)
                        })
                        .collect();
                    self.people.picked.retain(|u| failed.contains(&u.user_id));
                    self.refresh_people_rows();
                    self.people_global(|p| {
                        p.set_busy(false);
                        p.set_invite_failed(names.join(", ").into());
                    });
                }
            }
            ChatEvent::RoomInfo(details) => self.show_info(details),
            ChatEvent::Members { room_id, members } => {
                for member in &members {
                    self.people
                        .names
                        .insert(member.user.user_id.clone(), member.user.clone());
                }
                let relevant = self.people.info_room.as_deref() == Some(room_id.as_str())
                    || self.open_room.as_deref() == Some(room_id.as_str());
                if !relevant {
                    return;
                }
                self.people.members = members;
                self.people.members_room = Some(room_id.clone());
                if self.people.info_room.as_deref() == Some(room_id.as_str()) {
                    self.refresh_member_rows();
                    self.people_global(|p| p.set_members_loading(false));
                }
                self.members_arrived(&room_id);
            }
            ChatEvent::Left { room_id } => {
                if self.people.info_room.as_deref() == Some(room_id.as_str()) {
                    self.close_info();
                }
            }
            ChatEvent::IgnoredUsers(users) => self.show_ignored(users),
            ChatEvent::Drafts(drafts) => self.drafts_loaded(drafts),
            ChatEvent::LinkPreview { url, preview } => self.link_preview_arrived(&url, preview),
            _ => {}
        }
    }

    /// An error ends a running request of the dialogs.
    pub(super) fn people_error(&mut self, error: UserError) {
        match error {
            UserError::UserNotFound | UserError::ChatCreateFailed => {
                self.people_global(|p| p.set_busy(false));
            }
            UserError::ChatChangeFailed | UserError::RoomNotFound => {
                self.people_global(|p| {
                    p.set_busy(false);
                    p.set_members_loading(false);
                    p.set_info_loading(false);
                });
            }
            _ => {}
        }
    }

    /// The selected chat changes: the info panel belongs to the old one.
    pub(super) fn people_room_changed(&mut self) {
        if self.people.info_room.is_some() {
            self.close_info();
        }
        self.people.members.clear();
        self.people.members_room = None;
    }

    pub(super) fn people_logged_out(&mut self) {
        self.close_people_dialog();
        self.close_info();
        let extras = std::mem::take(&mut self.people.extras);
        self.people = PeopleState {
            results: Rc::clone(&self.people.results),
            picked_rows: Rc::clone(&self.people.picked_rows),
            member_rows: Rc::clone(&self.people.member_rows),
            ignored_rows: Rc::clone(&self.people.ignored_rows),
            extras: extras.reset(),
            links: Links::default(),
            ..PeopleState::default()
        };
        self.people.member_rows.set_vec(Vec::new());
        self.people.ignored_rows.set_vec(Vec::new());
    }

    /// An avatar arrived: update every people list that shows it.
    pub(super) fn people_avatar_loaded(&mut self, mxc: &str) {
        let shows = |u: &UserRef| u.avatar_url.as_deref() == Some(mxc);
        if self.people.found.iter().any(shows) || self.people.picked.iter().any(shows) {
            self.refresh_people_rows();
        }
        if self.people.members.iter().any(|m| shows(&m.user)) {
            if self.people.info_room.is_some() {
                self.refresh_member_rows();
            }
            self.refresh_mention_rows();
        }
        if self
            .people
            .info
            .as_ref()
            .is_some_and(|d| d.avatar_url.as_deref() == Some(mxc))
            && let Some(image) = self.avatars.get(Some(mxc))
        {
            self.people_global(|p| {
                p.set_info_avatar(image);
                p.set_info_has_avatar(true);
            });
        }
    }
}

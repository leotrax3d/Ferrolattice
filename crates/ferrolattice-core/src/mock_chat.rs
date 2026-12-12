//! Mock people and chat management: a fake user directory, new chats and
//! groups, members with roles, moderation, ignored users, drafts and a link
//! preview card.

use std::collections::HashMap;

use super::{Event, ListDiff, Mock, MockRoom, RoomSummary, Text, UserRef, data, me, now_ms, user};
use crate::{
    ChatCommand, ChatEvent, Draft, LinkPreview, Member, MemberRole, MessageContent, NewGroup,
    PaginationState, RoomDetails, SearchHit, TimelineItemKind, UserError,
};

/// People state of the mock.
#[derive(Default)]
pub(super) struct People {
    topics: HashMap<String, String>,
    roles: HashMap<(String, String), MemberRole>,
    invited: HashMap<String, Vec<UserRef>>,
    ignored: Vec<String>,
    drafts: HashMap<String, String>,
    created: usize,
}

/// The fake user directory: every first name with every last name.
fn directory() -> Vec<UserRef> {
    let mut users = Vec::new();
    for first in data::FIRST {
        for last in data::LAST.iter().take(4) {
            users.push(user(&format!("{first} {last}")));
        }
    }
    users
}

fn room_number(room_id: &str) -> Option<usize> {
    room_id
        .strip_prefix("!room")?
        .split(':')
        .next()?
        .parse()
        .ok()
}

fn level(role: MemberRole) -> i64 {
    match role {
        MemberRole::Creator => i64::MAX,
        other => other.level(),
    }
}

impl Mock<'_> {
    pub(super) fn chat_login_events(&self) {
        let drafts = self
            .rooms
            .iter()
            .filter(|room| room_number(&room.summary.room_id) == Some(4))
            .map(|room| Draft {
                room_id: room.summary.room_id.clone(),
                text: Text::new("Don't forget the tickets for"),
            })
            .chain(self.people.drafts.iter().map(|(room_id, text)| Draft {
                room_id: room_id.clone(),
                text: Text::new(text.as_str()),
            }))
            .collect();
        self.emit(Event::Chat(ChatEvent::Drafts(drafts)));
        self.emit_ignored();
    }

    /// Searches the generated (and sent) messages of a chat.
    fn search_messages(&mut self, room_id: &str, query: Text) {
        let Some(index) = self.room_index(room_id) else {
            return;
        };
        let items = match &self.open {
            Some(open) if open.room_id == room_id => open.items.clone(),
            _ => super::build_items(&self.rooms[index], index),
        };
        let mut hits: Vec<SearchHit> = items
            .iter()
            .rev()
            .filter_map(|item| match &item.kind {
                TimelineItemKind::Message(m) => match (&m.content, &m.event_id) {
                    (MessageContent::Text { body, .. }, Some(event_id))
                        if crate::search::matches(body.as_str(), query.as_str()) =>
                    {
                        Some(SearchHit {
                            event_id: event_id.clone(),
                            sender: m.sender.clone(),
                            is_own: m.is_own,
                            timestamp_ms: m.timestamp_ms,
                            body: body.clone(),
                        })
                    }
                    _ => None,
                },
                _ => None,
            })
            .take(crate::search::MAX_HITS)
            .collect();
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.timestamp_ms));
        let local_only = self.rooms[index].summary.is_encrypted == Some(true);
        self.emit_chat(ChatEvent::MessageSearch {
            room_id: room_id.to_owned(),
            query,
            hits,
            local_only,
        });
    }

    /// Delivers the older items down to `event_id` (all at once).
    fn load_until(&mut self, room_id: &str, event_id: &str) {
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            return;
        };
        let position = open.items.iter().position(|i| {
            matches!(&i.kind, TimelineItemKind::Message(m) if m.event_id.as_deref() == Some(event_id))
        });
        let found = position.is_some();
        let mut diffs = Vec::new();
        if let Some(pos) = position.filter(|pos| *pos < open.loaded_from) {
            diffs = open.items[pos..open.loaded_from]
                .iter()
                .rev()
                .cloned()
                .map(ListDiff::PushFront)
                .collect();
            open.loaded_from = pos;
        }
        let state = if open.loaded_from == 0 {
            PaginationState::ReachedStart
        } else {
            PaginationState::Idle
        };
        let room_id = room_id.to_owned();
        if !diffs.is_empty() {
            self.emit(Event::Timeline {
                room_id: room_id.clone(),
                diffs,
            });
        }
        self.emit(Event::Pagination {
            room_id: room_id.clone(),
            state,
        });
        self.emit_chat(ChatEvent::EventLoaded {
            room_id,
            event_id: event_id.to_owned(),
            found,
        });
    }

    fn emit_chat(&self, event: ChatEvent) {
        self.emit(Event::Chat(event));
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn handle_chat(&mut self, command: ChatCommand) {
        match command {
            ChatCommand::SearchUsers { query } => {
                let term = query.trim().to_lowercase();
                let mut users: Vec<UserRef> = Vec::new();
                if term.starts_with('@') && term.contains(':') && term.len() > 3 {
                    users.push(UserRef {
                        user_id: query.trim().to_owned(),
                        display_name: None,
                        avatar_url: None,
                    });
                }
                if !term.is_empty() {
                    users.extend(
                        directory()
                            .into_iter()
                            .filter(|u| {
                                u.user_id.contains(&term)
                                    || u.display_name
                                        .as_deref()
                                        .is_some_and(|n| n.to_lowercase().contains(&term))
                            })
                            .filter(|u| users.iter().all(|known| known.user_id != u.user_id))
                            .take(20)
                            .collect::<Vec<_>>(),
                    );
                }
                self.emit_chat(ChatEvent::UserSearch { query, users });
            }
            ChatCommand::SearchMessages { room_id, query } => {
                self.search_messages(&room_id, query);
            }
            ChatCommand::LoadUntil { room_id, event_id } => self.load_until(&room_id, &event_id),
            ChatCommand::StartDirectChat { user_id } => self.start_direct(&user_id),
            ChatCommand::CreateGroup(group) => self.create_group(group),
            ChatCommand::InviteUsers { room_id, user_ids } => {
                let mut failed = Vec::new();
                for id in user_ids {
                    if id.contains("fail") || !id.starts_with('@') {
                        failed.push(id);
                    } else {
                        let person =
                            directory()
                                .into_iter()
                                .find(|u| u.user_id == id)
                                .unwrap_or(UserRef {
                                    user_id: id,
                                    display_name: None,
                                    avatar_url: None,
                                });
                        self.people
                            .invited
                            .entry(room_id.clone())
                            .or_default()
                            .push(person);
                    }
                }
                self.emit_chat(ChatEvent::Invited {
                    room_id: room_id.clone(),
                    failed,
                });
                self.emit_room_info(&room_id);
                self.emit_members(&room_id);
            }
            ChatCommand::LoadRoomInfo { room_id } => self.emit_room_info(&room_id),
            ChatCommand::LoadMembers { room_id } => self.emit_members(&room_id),
            ChatCommand::SetRoomName { room_id, name } => {
                if let Some(i) = self.room_index(&room_id) {
                    name.trim().clone_into(&mut self.rooms[i].summary.name);
                    self.emit_set(i);
                }
                self.emit_room_info(&room_id);
            }
            ChatCommand::SetRoomTopic { room_id, topic } => {
                self.people
                    .topics
                    .insert(room_id.clone(), topic.trim().to_owned());
                self.emit_room_info(&room_id);
            }
            ChatCommand::SetRoomAvatar { room_id, path } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms[i].summary.avatar_path = path.filter(|p| p.is_file());
                    self.emit_set(i);
                }
                self.emit_room_info(&room_id);
            }
            ChatCommand::LeaveRoom { room_id } => {
                if let Some(i) = self.room_index(&room_id) {
                    if self.open.as_ref().is_some_and(|o| o.room_id == room_id) {
                        self.open = None;
                    }
                    self.rooms.remove(i);
                    self.emit(Event::RoomList(vec![ListDiff::Remove { index: i }]));
                    self.emit_chat(ChatEvent::Left { room_id });
                }
            }
            ChatCommand::KickUser { room_id, user_id }
            | ChatCommand::BanUser { room_id, user_id } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms[i].people.retain(|p| p.user_id != user_id);
                }
                if let Some(list) = self.people.invited.get_mut(&room_id) {
                    list.retain(|p| p.user_id != user_id);
                }
                self.emit_room_info(&room_id);
                self.emit_members(&room_id);
            }
            ChatCommand::SetMemberRole {
                room_id,
                user_id,
                role,
            } => {
                self.people.roles.insert((room_id.clone(), user_id), role);
                self.emit_members(&room_id);
            }
            ChatCommand::IgnoreUser { user_id } => {
                if !self.people.ignored.contains(&user_id) {
                    self.people.ignored.push(user_id);
                    self.people.ignored.sort();
                }
                self.emit_ignored();
            }
            ChatCommand::UnignoreUser { user_id } => {
                self.people.ignored.retain(|id| *id != user_id);
                self.emit_ignored();
            }
            ChatCommand::LoadIgnoredUsers => self.emit_ignored(),
            ChatCommand::SaveDraft { room_id, text } => {
                if text.trim().is_empty() {
                    self.people.drafts.remove(&room_id);
                } else {
                    self.people.drafts.insert(room_id, text.into_string());
                }
            }
            ChatCommand::FetchLinkPreview { url } => {
                let preview = url.contains("example.org").then(|| LinkPreview {
                    title: "A small guide to city gardens".to_owned(),
                    description: "Which herbs grow on a balcony, how often to water them \
                                  and what to plant in autumn."
                        .to_owned(),
                    site: Some("example.org".to_owned()),
                    image: None,
                });
                self.emit_chat(ChatEvent::LinkPreview { url, preview });
            }
        }
    }

    fn emit_ignored(&self) {
        let users = self
            .people
            .ignored
            .iter()
            .map(|id| {
                directory()
                    .into_iter()
                    .find(|u| u.user_id == *id)
                    .unwrap_or(UserRef {
                        user_id: id.clone(),
                        display_name: None,
                        avatar_url: None,
                    })
            })
            .collect();
        self.emit_chat(ChatEvent::IgnoredUsers(users));
    }

    fn start_direct(&mut self, user_id: &str) {
        if !user_id.starts_with('@') || !user_id.contains(':') {
            self.emit(Event::Error(UserError::UserNotFound));
            return;
        }
        if let Some(room) = self
            .rooms
            .iter()
            .find(|r| r.summary.is_direct && !r.summary.is_invite && r.people[0].user_id == user_id)
        {
            self.emit_chat(ChatEvent::ChatReady {
                room_id: room.summary.room_id.clone(),
                created: false,
            });
            return;
        }
        let person = directory()
            .into_iter()
            .find(|u| u.user_id == user_id)
            .unwrap_or(UserRef {
                user_id: user_id.to_owned(),
                display_name: None,
                avatar_url: None,
            });
        let name = person
            .display_name
            .clone()
            .unwrap_or_else(|| user_id.to_owned());
        let room_id = self.add_room(name, true, true, vec![person]);
        self.emit_chat(ChatEvent::ChatReady {
            room_id,
            created: true,
        });
    }

    fn create_group(&mut self, group: NewGroup) {
        let people: Vec<UserRef> = group
            .invite
            .iter()
            .map(|id| {
                directory()
                    .into_iter()
                    .find(|u| u.user_id == *id)
                    .unwrap_or(UserRef {
                        user_id: id.clone(),
                        display_name: None,
                        avatar_url: None,
                    })
            })
            .collect();
        let name = if group.name.trim().is_empty() {
            "New group".to_owned()
        } else {
            group.name.trim().to_owned()
        };
        let room_id = self.add_room(name, false, group.encrypted, Vec::new());
        if let Some(topic) = group.topic.filter(|t| !t.trim().is_empty()) {
            self.people.topics.insert(room_id.clone(), topic);
        }
        if let Some(i) = self.room_index(&room_id) {
            self.rooms[i].summary.avatar_path = group.avatar.filter(|p| p.is_file());
            if self.rooms[i].summary.avatar_path.is_some() {
                self.emit_set(i);
            }
        }
        self.people.invited.insert(room_id.clone(), people);
        self.emit_chat(ChatEvent::ChatReady {
            room_id,
            created: true,
        });
    }

    fn add_room(
        &mut self,
        name: String,
        direct: bool,
        encrypted: bool,
        people: Vec<UserRef>,
    ) -> String {
        self.people.created += 1;
        let room_id = format!("!new{}:mock.invalid", self.people.created);
        let summary = RoomSummary {
            room_id: room_id.clone(),
            name,
            avatar_url: None,
            avatar_path: None,
            is_invite: false,
            inviter: None,
            is_direct: direct,
            is_encrypted: Some(encrypted),
            is_pinned: false,
            is_archived: false,
            unread_messages: 0,
            unread_mentions: 0,
            unread_notifications: 0,
            marked_unread: false,
            is_muted: false,
            last_message: None,
            timestamp_ms: now_ms(),
        };
        self.rooms.insert(
            0,
            MockRoom {
                summary: summary.clone(),
                people,
                message_count: 0,
            },
        );
        self.emit(Event::RoomList(vec![ListDiff::Insert {
            index: 0,
            value: summary,
        }]));
        room_id
    }

    /// The user's own role: admin in new chats, direct chats and every
    /// other generated group.
    fn own_role(room_id: &str, direct: bool) -> MemberRole {
        match room_number(room_id) {
            Some(n) if !direct && n % 2 == 1 => MemberRole::User,
            _ => MemberRole::Admin,
        }
    }

    fn member_role(&self, room_id: &str, index: usize, user_id: &str) -> MemberRole {
        if let Some(role) = self
            .people
            .roles
            .get(&(room_id.to_owned(), user_id.to_owned()))
        {
            return *role;
        }
        match index {
            0 => MemberRole::Admin,
            1 => MemberRole::Moderator,
            _ => MemberRole::User,
        }
    }

    fn emit_room_info(&self, room_id: &str) {
        let Some(i) = self.room_index(room_id) else {
            self.emit(Event::Error(UserError::RoomNotFound));
            return;
        };
        let room = &self.rooms[i];
        let direct = room.summary.is_direct;
        let own = Self::own_role(room_id, direct);
        let admin = own <= MemberRole::Moderator;
        let topic =
            self.people.topics.get(room_id).cloned().or_else(|| {
                (!direct).then(|| "Plans, photos and everything in between.".to_owned())
            });
        self.emit_chat(ChatEvent::RoomInfo(RoomDetails {
            room_id: room_id.to_owned(),
            name: room.summary.name.clone(),
            topic: topic.filter(|t| !t.is_empty()),
            avatar_url: None,
            avatar_path: room.summary.avatar_path.clone(),
            is_encrypted: room.summary.is_encrypted.unwrap_or_default(),
            is_direct: direct,
            direct_user: direct.then(|| room.people.first().cloned()).flatten(),
            member_count: u64::try_from(room.people.len() + 1).unwrap_or(0),
            own_role: own,
            can_rename: admin,
            can_change_topic: admin,
            can_change_avatar: admin,
            can_invite: !room.summary.is_invite,
        }));
    }

    fn emit_members(&self, room_id: &str) {
        let Some(i) = self.room_index(room_id) else {
            return;
        };
        let room = &self.rooms[i];
        let own = Self::own_role(room_id, room.summary.is_direct);
        let mut members = vec![Member {
            user: me(),
            role: own,
            invited: false,
            is_own: true,
            can_kick: false,
            can_ban: false,
            can_change_role: false,
        }];
        let invited = self.people.invited.get(room_id);
        let people = room
            .people
            .iter()
            .map(|p| (p, false))
            .chain(invited.into_iter().flatten().map(|p| (p, true)));
        for (index, (person, is_invited)) in people.enumerate() {
            let role = if is_invited {
                MemberRole::User
            } else {
                self.member_role(room_id, index, &person.user_id)
            };
            let above = level(own) > level(role) && own <= MemberRole::Moderator;
            members.push(Member {
                user: person.clone(),
                role,
                invited: is_invited,
                is_own: false,
                can_kick: above,
                can_ban: above,
                can_change_role: above && own <= MemberRole::Admin,
            });
        }
        crate::chat::sort_members(&mut members);
        self.emit_chat(ChatEvent::Members {
            room_id: room_id.to_owned(),
            members,
        });
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::super::{Mock, make_rooms, media, threads};
    use super::*;

    fn chat_events(rx: &mut mpsc::UnboundedReceiver<Event>) -> Vec<ChatEvent> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let Event::Chat(event) = event {
                out.push(event);
            }
        }
        out
    }

    #[test]
    fn direct_chats_are_reused_and_groups_created() {
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = Mock {
            display_name: None,
            picture: None,
            events: &events,
            rooms: make_rooms(),
            open: None,
            later: Vec::new(),
            logged_in: true,
            qr: None,
            files: media::Files::default(),
            voice: media::Voice::default(),
            spaces: threads::make_spaces(),
            joined_extra: Vec::new(),
            threads: threads::Threads::default(),
            people: People::default(),
        };
        let existing = mock
            .rooms
            .iter()
            .find(|r| r.summary.is_direct && !r.summary.is_invite)
            .map(|r| (r.summary.room_id.clone(), r.people[0].user_id.clone()));
        let Some((room_id, user_id)) = existing else {
            return;
        };
        mock.handle_chat(ChatCommand::StartDirectChat { user_id });
        assert_eq!(
            chat_events(&mut rx),
            [ChatEvent::ChatReady {
                room_id,
                created: false
            }]
        );

        mock.handle_chat(ChatCommand::CreateGroup(NewGroup {
            name: "Trip".to_owned(),
            topic: None,
            avatar: None,
            encrypted: true,
            invite: vec!["@alex.meyer:mock.invalid".to_owned()],
        }));
        let events = chat_events(&mut rx);
        assert!(matches!(
            events.as_slice(),
            [ChatEvent::ChatReady { created: true, .. }]
        ));
        let new_id = mock.rooms[0].summary.room_id.clone();
        mock.handle_chat(ChatCommand::LoadMembers {
            room_id: new_id.clone(),
        });
        let events = chat_events(&mut rx);
        assert!(matches!(
            events.as_slice(),
            [ChatEvent::Members { members, .. }] if members.len() == 2 && members[1].invited
        ));

        mock.handle_chat(ChatCommand::SearchUsers {
            query: Text::new("alex"),
        });
        let events = chat_events(&mut rx);
        assert!(matches!(
            events.as_slice(),
            [ChatEvent::UserSearch { users, .. }] if users.len() == 4
        ));
    }
}

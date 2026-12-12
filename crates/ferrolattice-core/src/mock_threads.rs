//! Mock spaces and threads: a few spaces (one nested) over the generated
//! rooms, thread roots with replies, and the thread panel's commands.

#![allow(clippy::similar_names)]

use std::collections::HashSet;

use super::{
    Event, Later, ListDiff, MessageContent, MessageItem, Mock, Rng, SendState, SpaceChild,
    SpaceSummary, Text, ThreadEntry, TimelineItem, TimelineItemKind, UserRef, build_items, me,
    now_ms, sentence,
};

/// The open thread.
pub(super) struct MockThread {
    room_id: String,
    root_id: String,
    items: Vec<TimelineItem>,
    next_txn: u64,
}

/// Thread state of the mock.
#[derive(Default)]
pub(super) struct Threads {
    pub(super) open: Option<MockThread>,
    /// Roots the user has read up to the end.
    read: HashSet<String>,
    /// Extra replies sent in this session, by root event ID.
    extra: std::collections::HashMap<String, u32>,
}

/// Replies of generated message `index` (0 = not a thread root).
pub(super) fn replies_of(index: usize) -> u32 {
    if index % 23 == 7 {
        2 + u32::try_from(index % 5).unwrap_or(0)
    } else {
        0
    }
}

fn space(id: &str, name: &str, parent: Option<&str>, depth: u8, rooms: &[usize]) -> SpaceSummary {
    SpaceSummary {
        room_id: format!("!space-{id}:mock.invalid"),
        name: name.to_owned(),
        avatar_url: None,
        avatar_path: None,
        parent_id: parent.map(|p| format!("!space-{p}:mock.invalid")),
        depth,
        room_ids: rooms
            .iter()
            .map(|i| format!("!room{i}:mock.invalid"))
            .collect(),
    }
}

/// Three spaces, one with a nested sub-space.
pub(super) fn make_spaces() -> Vec<SpaceSummary> {
    vec![
        space("a", "Neighbourhood", None, 0, &[0, 3, 6, 9, 12]),
        space("a1", "Neighbourhood events", Some("a"), 1, &[9, 12]),
        space("b", "Studio", None, 0, &[1, 15, 18]),
        space("c", "Reading circle", None, 0, &[21, 24]),
    ]
}

impl Mock<'_> {
    pub(super) fn browse_space(&mut self, space_id: &str) {
        let Some(space) = self.spaces.iter().find(|s| s.room_id == space_id) else {
            self.emit(Event::Error(crate::UserError::SpaceUnavailable));
            return;
        };
        let mut children: Vec<SpaceChild> = space
            .room_ids
            .iter()
            .filter_map(|id| self.rooms.iter().find(|r| &r.summary.room_id == id))
            .map(|room| SpaceChild {
                room_id: room.summary.room_id.clone(),
                name: room.summary.name.clone(),
                topic: None,
                avatar_url: None,
                is_space: false,
                member_count: 3 + room.people.len() as u64,
                joined: true,
                suggested: false,
                via: vec!["mock.invalid".to_owned()],
            })
            .collect();
        let tag = space_id
            .trim_start_matches("!space-")
            .trim_end_matches(":mock.invalid");
        for (i, (name, topic)) in [
            ("Open workshop", "Tools, tips and tea on Thursdays"),
            ("Community library", "Swap and borrow books"),
        ]
        .into_iter()
        .enumerate()
        {
            children.push(SpaceChild {
                room_id: format!("!extra-{tag}-{i}:mock.invalid"),
                name: name.to_owned(),
                topic: Some(topic.to_owned()),
                avatar_url: None,
                is_space: false,
                member_count: 12 + 7 * i as u64,
                joined: self
                    .joined_extra
                    .contains(&format!("!extra-{tag}-{i}:mock.invalid")),
                suggested: i == 0,
                via: vec!["mock.invalid".to_owned()],
            });
        }
        let space_id = space_id.to_owned();
        self.emit(Event::SpaceChildren {
            space_id,
            children,
            complete: true,
        });
    }

    pub(super) fn join_space_room(&mut self, room_id: &str) {
        if !room_id.starts_with("!extra-") || self.joined_extra.iter().any(|r| r == room_id) {
            self.emit(Event::Error(crate::UserError::JoinFailed));
            return;
        }
        self.joined_extra.push(room_id.to_owned());
        let mut rng = Rng(7);
        let name = if room_id.ends_with("-0:mock.invalid") {
            "Open workshop"
        } else {
            "Community library"
        };
        let mut summary = self.rooms[0].summary.clone();
        room_id.clone_into(&mut summary.room_id);
        name.clone_into(&mut summary.name);
        summary.is_direct = false;
        summary.is_invite = false;
        summary.unread_messages = 0;
        summary.unread_notifications = 0;
        summary.timestamp_ms = now_ms();
        let _ = rng.next();
        let people = self.rooms[0].people.clone();
        self.rooms.insert(
            0,
            super::MockRoom {
                summary: summary.clone(),
                people,
                message_count: 12,
            },
        );
        // The room belongs to the space it was found in.
        let tag = room_id.trim_start_matches("!extra-");
        let space_tag = tag.rsplit_once('-').map_or("a", |(t, _)| t);
        let space_id = format!("!space-{space_tag}:mock.invalid");
        let ids: Vec<(String, u8)> = {
            let mut chain = vec![(space_id.clone(), 0)];
            let mut current = self.spaces.iter().find(|s| s.room_id == space_id);
            while let Some(parent) = current.and_then(|s| s.parent_id.clone()) {
                current = self.spaces.iter().find(|s| s.room_id == parent);
                chain.push((parent, 0));
            }
            chain
        };
        for space in &mut self.spaces {
            if ids.iter().any(|(id, _)| *id == space.room_id) {
                space.room_ids.push(room_id.to_owned());
            }
        }
        self.emit(Event::RoomList(vec![ListDiff::PushFront(summary)]));
        self.emit(Event::Spaces(self.spaces.clone()));
        self.emit(Event::SpaceRoomJoined {
            room_id: room_id.to_owned(),
        });
    }

    fn thread_root(&self, room_id: &str, root_id: &str) -> Option<MessageItem> {
        self.open
            .as_ref()
            .filter(|o| o.room_id == room_id)?
            .items
            .iter()
            .find_map(|item| match &item.kind {
                TimelineItemKind::Message(m) if m.event_id.as_deref() == Some(root_id) => {
                    Some(m.clone())
                }
                _ => None,
            })
    }

    pub(super) fn open_thread(&mut self, room_id: &str, root_id: &str) {
        let Some(root) = self.thread_root(room_id, root_id) else {
            self.emit(Event::Error(crate::UserError::ThreadUnavailable));
            return;
        };
        let people = self
            .room_index(room_id)
            .map(|i| self.rooms[i].people.clone())
            .unwrap_or_default();
        let mut rng = Rng(root.timestamp_ms ^ 0x5eed);
        let extra = self.threads.extra.get(root_id).copied().unwrap_or(0);
        let count = root.thread_replies.saturating_sub(extra) as usize;
        let mut items = vec![TimelineItem {
            id: format!("t-root-{root_id}"),
            kind: TimelineItemKind::Message(root.clone()),
        }];
        let mut ts = root.timestamp_ms;
        for k in 0..count {
            ts += 60_000 * (1 + rng.below(30) as u64);
            let own = rng.below(3) == 0;
            let sender = if own || people.is_empty() {
                me()
            } else {
                people[rng.below(people.len())].clone()
            };
            items.push(reply_item(
                root_id,
                k,
                sender,
                own,
                ts,
                Text::new(sentence(&mut rng)),
            ));
        }
        self.threads.open = Some(MockThread {
            room_id: room_id.to_owned(),
            root_id: root_id.to_owned(),
            items: items.clone(),
            next_txn: 0,
        });
        self.emit(Event::ThreadTimeline {
            room_id: room_id.to_owned(),
            root_id: root_id.to_owned(),
            diffs: vec![ListDiff::Reset(items)],
        });
    }

    pub(super) fn close_thread(&mut self) {
        self.threads.open = None;
    }

    pub(super) fn mark_thread_read(&mut self) {
        if let Some(thread) = &self.threads.open {
            self.threads.read.insert(thread.root_id.clone());
        }
    }

    pub(super) fn send_thread_text(&mut self, room_id: &str, body: &Text) {
        let Some(thread) = self.threads.open.as_mut().filter(|t| t.room_id == room_id) else {
            self.emit(Event::Error(crate::UserError::RoomNotOpen));
            return;
        };
        thread.next_txn += 1;
        let txn = format!("ttxn{}", thread.next_txn);
        let item = TimelineItem {
            id: format!("tlocal-{txn}"),
            kind: TimelineItemKind::Message(MessageItem {
                mentions_me: false,
                event_id: None,
                transaction_id: Some(txn.clone()),
                sender: me(),
                is_own: true,
                timestamp_ms: now_ms(),
                content: MessageContent::Text {
                    body: body.clone(),
                    html: None,
                },
                edited: false,
                send_state: SendState::Sending,
                read_by: Vec::new(),
                reactions: Vec::new(),
                reply_to: None,
                editable: true,
                thread_replies: 0,
            }),
        };
        thread.items.push(item.clone());
        let root_id = thread.root_id.clone();
        self.emit(Event::ThreadTimeline {
            room_id: room_id.to_owned(),
            root_id: root_id.clone(),
            diffs: vec![ListDiff::PushBack(item)],
        });
        self.after(
            600,
            Later::ThreadSent {
                room_id: room_id.to_owned(),
                root_id,
                txn,
            },
        );
    }

    /// The echo of a thread reply turns "sent"; the root counts one more reply.
    pub(super) fn thread_sent(&mut self, room_id: &str, root_id: &str, txn: &str) {
        let Some(thread) = self
            .threads
            .open
            .as_mut()
            .filter(|t| t.room_id == room_id && t.root_id == root_id)
        else {
            return;
        };
        let Some(pos) = thread.items.iter().rposition(|i| {
            matches!(&i.kind, TimelineItemKind::Message(m) if m.transaction_id.as_deref() == Some(txn))
        }) else {
            return;
        };
        if let TimelineItemKind::Message(m) = &mut thread.items[pos].kind {
            m.send_state = SendState::Sent;
            m.transaction_id = None;
            m.event_id = Some(format!("$sent-{txn}"));
        }
        let value = thread.items[pos].clone();
        self.emit(Event::ThreadTimeline {
            room_id: room_id.to_owned(),
            root_id: root_id.to_owned(),
            diffs: vec![ListDiff::Set { index: pos, value }],
        });
        self.count_reply(room_id, root_id);
        let user = self
            .room_index(room_id)
            .and_then(|i| self.rooms[i].people.first().cloned());
        if let Some(user) = user {
            self.after(
                2000,
                Later::ThreadReply {
                    room_id: room_id.to_owned(),
                    root_id: root_id.to_owned(),
                    user,
                },
            );
        }
    }

    pub(super) fn thread_reply(&mut self, room_id: &str, root_id: &str, user: UserRef) {
        let Some(thread) = self
            .threads
            .open
            .as_mut()
            .filter(|t| t.room_id == room_id && t.root_id == root_id)
        else {
            return;
        };
        thread.next_txn += 1;
        let mut rng = Rng(now_ms());
        let item = reply_item(
            root_id,
            1000 + usize::try_from(thread.next_txn).unwrap_or(0),
            user,
            false,
            now_ms(),
            Text::new(sentence(&mut rng)),
        );
        thread.items.push(item.clone());
        self.emit(Event::ThreadTimeline {
            room_id: room_id.to_owned(),
            root_id: root_id.to_owned(),
            diffs: vec![ListDiff::PushBack(item)],
        });
        self.count_reply(room_id, root_id);
    }

    /// Raises the reply count of the root in the room timeline.
    fn count_reply(&mut self, room_id: &str, root_id: &str) {
        *self.threads.extra.entry(root_id.to_owned()).or_insert(0) += 1;
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            return;
        };
        let Some(pos) = open.items.iter().position(|i| {
            matches!(&i.kind, TimelineItemKind::Message(m) if m.event_id.as_deref() == Some(root_id))
        }) else {
            return;
        };
        if let TimelineItemKind::Message(m) = &mut open.items[pos].kind {
            m.thread_replies += 1;
        }
        if pos >= open.loaded_from {
            let value = open.items[pos].clone();
            let index = pos - open.loaded_from;
            self.emit(Event::Timeline {
                room_id: room_id.to_owned(),
                diffs: vec![ListDiff::Set { index, value }],
            });
        }
    }

    pub(super) fn load_threads(&mut self, room_id: &str) {
        let Some(ri) = self.room_index(room_id) else {
            self.emit(Event::Error(crate::UserError::RoomNotFound));
            return;
        };
        let mut entries = Vec::new();
        for item in build_items(&self.rooms[ri], ri).iter().rev() {
            let TimelineItemKind::Message(m) = &item.kind else {
                continue;
            };
            let extra = m
                .event_id
                .as_ref()
                .and_then(|id| self.threads.extra.get(id))
                .copied()
                .unwrap_or(0);
            if m.thread_replies == 0 {
                continue;
            }
            let root_id = m.event_id.clone().unwrap_or_default();
            let replies = m.thread_replies + extra;
            let latest_sender = self.rooms[ri].people.first().cloned();
            entries.push(ThreadEntry {
                unread: entries.len() % 3 == 0 && !self.threads.read.contains(&root_id),
                root_id,
                root_sender: m.sender.clone(),
                root: m.content.clone(),
                replies,
                latest_sender,
                latest: Some(MessageContent::Text {
                    body: Text::new("Sounds good to me, see you there."),
                    html: None,
                }),
                timestamp_ms: m.timestamp_ms + 3_600_000,
            });
            if entries.len() == 12 {
                break;
            }
        }
        self.emit(Event::ThreadList {
            room_id: room_id.to_owned(),
            threads: entries,
        });
    }
}

fn reply_item(
    root_id: &str,
    k: usize,
    sender: UserRef,
    own: bool,
    timestamp_ms: u64,
    body: Text,
) -> TimelineItem {
    TimelineItem {
        id: format!("t-{root_id}-{k}"),
        kind: TimelineItemKind::Message(MessageItem {
            mentions_me: false,
            event_id: Some(format!("$t{k}-{root_id}")),
            transaction_id: None,
            sender,
            is_own: own,
            timestamp_ms,
            content: MessageContent::Text { body, html: None },
            edited: false,
            send_state: SendState::Sent,
            read_by: Vec::new(),
            reactions: Vec::new(),
            reply_to: None,
            editable: own,
            thread_replies: 0,
        }),
    }
}

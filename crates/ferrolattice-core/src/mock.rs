//! Mock backend (feature `mock`): answers the same [`Command`]s with the same
//! [`Event`]s as the real backend, but with generated, neutral fake data.
//!
//! The UI cannot tell the difference. It is meant for layout work and scroll
//! tests: the first room holds 10,000 messages that are delivered like the real
//! timeline does it (the newest page first, older ones on back-pagination).
//! Sending a message shows a local echo that turns into "sent" after a moment;
//! a text containing "fail" fails so that retry can be tried; in most rooms
//! somebody answers with a typing indicator first.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc::{self, error::TryRecvError};

#[path = "mock_chat.rs"]
mod chat;
#[path = "mock_media.rs"]
mod media;
#[path = "mock_polls.rs"]
mod polls;
#[path = "mock_threads.rs"]
mod threads;

use crate::{
    Command, Event, HomeserverInfo, LastMessage, ListDiff, LocationInfo, MessageContent,
    MessageItem, PaginationState, PollAnswer, PollInfo, QrStep, RoomSummary, SendState,
    SessionInfo, SessionState, SpaceChild, SpaceSummary, StateChange, StateChangeItem, SyncMode,
    SyncState, Text, ThreadEntry, TimelineItem, TimelineItemKind, UserError, UserRef,
};

// Generated data: casts between small numbers are fine here.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
mod data {
    pub const FIRST: [&str; 16] = [
        "Alex", "Robin", "Sam", "Jamie", "Casey", "Morgan", "Taylor", "Quinn", "Jordan", "Riley",
        "Avery", "Charlie", "Dana", "Eli", "Finn", "Kim",
    ];
    pub const LAST: [&str; 12] = [
        "Meyer",
        "Lindqvist",
        "Okafor",
        "Novak",
        "Silva",
        "Hart",
        "Brandt",
        "Moreau",
        "Kaya",
        "Ito",
        "Rossi",
        "Weber",
    ];
    pub const GROUPS: [&str; 10] = [
        "Book club",
        "Hiking weekend",
        "Project Alpha",
        "Garden team",
        "Game night",
        "Family",
        "Flat share",
        "Football friends",
        "Cooking ideas",
        "Street art",
    ];
    pub const WORDS: [&str; 40] = [
        "the", "plan", "tomorrow", "works", "for", "me", "maybe", "later", "great", "idea",
        "let's", "meet", "at", "noon", "did", "you", "see", "that", "new", "thing", "really",
        "nice", "thanks", "I", "will", "bring", "some", "coffee", "and", "cake", "sounds", "good",
        "see", "you", "there", "no", "problem", "at", "all", "soon",
    ];
}

/// Small deterministic generator, so the fake data is the same on every start.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n.max(1) as u64).unwrap_or(0)
    }
}

const DAY_MS: u64 = 86_400_000;
/// Messages delivered when a room opens, and per back-pagination page.
const FIRST_PAGE: usize = 60;
const MY_ID: &str = "@me:mock.invalid";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

/// Picture seed of a generated person: two thirds of them have a picture.
fn face_seed(name: &str) -> Option<u64> {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    }) >> 16;
    (hash % 3 != 0).then_some(hash % 1800)
}

fn user(name: &str) -> UserRef {
    UserRef {
        user_id: format!("@{}:mock.invalid", name.to_lowercase().replace(' ', ".")),
        display_name: Some(name.to_owned()),
        avatar_url: face_seed(name).map(|seed| format!("mxc://mock.invalid/face{seed:x}")),
    }
}

/// The picture seed inside a generated avatar URI.
fn seed_of(mxc: &str) -> Option<u64> {
    u64::from_str_radix(mxc.strip_prefix("mxc://mock.invalid/face")?, 16).ok()
}

fn me() -> UserRef {
    UserRef {
        user_id: MY_ID.to_owned(),
        display_name: Some("Me".to_owned()),
        avatar_url: None,
    }
}

fn sentence(rng: &mut Rng) -> String {
    let long = rng.below(10) == 0;
    let n = if long {
        18 + rng.below(40)
    } else {
        1 + rng.below(9)
    };
    let mut s = String::new();
    for i in 0..n {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(data::WORDS[rng.below(data::WORDS.len())]);
    }
    let mut chars = s.chars();
    let mut out: String = chars
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    out.push_str(chars.as_str());
    out.push(['.', '!', '?', ' '][rng.below(4)]);
    out.trim_end().to_owned()
}

struct MockRoom {
    summary: RoomSummary,
    /// Names of the other people (one for direct chats).
    people: Vec<UserRef>,
    /// Number of generated messages.
    message_count: usize,
}

/// The open room: all of its items, and how many of the newest are delivered.
struct Open {
    room_id: String,
    items: Vec<TimelineItem>,
    /// Index into `items` of the oldest delivered item.
    loaded_from: usize,
    next_txn: u64,
}

enum Later {
    SendDone {
        room_id: String,
        txn: String,
        fail: bool,
    },
    TypingStart {
        room_id: String,
        user: UserRef,
    },
    Reply {
        room_id: String,
        user: UserRef,
    },
    ThreadSent {
        room_id: String,
        root_id: String,
        txn: String,
    },
    ThreadReply {
        room_id: String,
        root_id: String,
        user: UserRef,
    },
    /// Other people vote in the open polls.
    PollVotes {
        room_id: String,
        rounds: u32,
    },
    /// The fake other device scans the QR code.
    QrScanned(crate::QrFlow),
    /// The fake other device approved; keys are transferred.
    QrSync(crate::QrFlow),
    /// The QR flow finishes.
    QrDone(crate::QrFlow),
    /// A person's read receipt moves to a message of the open chat.
    Receipt {
        room_id: String,
        user_id: String,
        event_id: String,
    },
}

struct Mock<'a> {
    events: &'a mpsc::UnboundedSender<Event>,
    rooms: Vec<MockRoom>,
    open: Option<Open>,
    later: Vec<(Instant, Later)>,
    logged_in: bool,
    /// The running QR flow.
    qr: Option<crate::QrFlow>,
    display_name: Option<Text>,
    picture: Option<String>,
    files: media::Files,
    voice: media::Voice,
    spaces: Vec<SpaceSummary>,
    /// Rooms joined through the space browser.
    joined_extra: Vec<String>,
    threads: threads::Threads,
    people: chat::People,
}

/// Runs the mock backend until [`Command::Shutdown`] or until the command
/// channel is closed.
pub(crate) fn run(
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: &mpsc::UnboundedSender<Event>,
) {
    let mut mock = Mock {
        events,
        rooms: make_rooms(),
        open: None,
        later: Vec::new(),
        logged_in: true,
        qr: None,
        display_name: None,
        picture: None,
        files: media::Files::default(),
        voice: media::Voice::default(),
        spaces: threads::make_spaces(),
        joined_extra: Vec::new(),
        threads: threads::Threads::default(),
        people: chat::People::default(),
    };
    mock.emit(Event::Ready);
    mock.login_events();
    loop {
        match commands.try_recv() {
            Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => break,
            Ok(command) => mock.handle(command),
            Err(TryRecvError::Empty) => {
                mock.run_due();
                mock.tick_voice();
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    mock.files.cleanup();
    mock.emit(Event::Stopped);
}

/// Number of generated rooms: 28, or `FERROLATTICE_MOCK_ROOMS` (28..=5000) for load tests.
fn room_count() -> usize {
    std::env::var("FERROLATTICE_MOCK_ROOMS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(28, |n| n.clamp(28, 5000))
}

fn make_rooms() -> Vec<MockRoom> {
    let mut rng = Rng(42);
    let now = now_ms();
    let mut rooms = Vec::new();
    for i in 0..room_count() {
        let group = i % 3 == 0 || i == 1;
        let people: Vec<UserRef> = if group {
            (0..3 + rng.below(4))
                .map(|_| {
                    user(&format!(
                        "{} {}",
                        data::FIRST[rng.below(16)],
                        data::LAST[rng.below(12)]
                    ))
                })
                .collect()
        } else {
            vec![user(&format!(
                "{} {}",
                data::FIRST[i % 16],
                data::LAST[(i * 5) % 12]
            ))]
        };
        let name = if i == 1 {
            "Large archive (10,000 messages)".to_owned()
        } else if group {
            format!("{} {}", data::GROUPS[i % 10], i)
        } else {
            people[0].display_name.clone().unwrap_or_default()
        };
        let message_count = if i == 1 { 10_000 } else { 20 + rng.below(250) };
        let is_invite = i == 5 || i == 17;
        let age = (i as u64) * (i as u64) * 17 * 60_000 + 40_000;
        let timestamp_ms = now.saturating_sub(age);
        let unread = if i % 4 == 2 {
            1 + rng.below(30) as u64
        } else {
            0
        };
        let sender = if group {
            people[rng.below(people.len())].clone()
        } else {
            people[0].clone()
        };
        let is_own = i % 5 == 1;
        let text = sentence(&mut rng);
        let summary = RoomSummary {
            room_id: format!("!room{i}:mock.invalid"),
            name,
            avatar_url: if group {
                None
            } else {
                people[0].avatar_url.clone()
            },
            avatar_path: None,
            is_invite,
            inviter: is_invite.then(|| people[0].clone()),
            is_direct: !group,
            is_encrypted: Some(i % 2 == 0),
            unread_messages: unread,
            unread_mentions: 0,
            unread_notifications: unread,
            marked_unread: false,
            is_muted: i % 7 == 4,
            is_pinned: matches!(i, 1 | 3),
            is_archived: i == 7,
            last_message: (!is_invite).then(|| LastMessage {
                sender: if is_own { me() } else { sender },
                is_own,
                content: MessageContent::Text {
                    body: Text::new(text),
                    html: None,
                },
                send_state: SendState::Sent,
            }),
            timestamp_ms,
        };
        rooms.push(MockRoom {
            summary,
            people,
            message_count,
        });
    }
    // The big room first, then newest activity first (as the real list is sorted).
    rooms.sort_by(|a, b| {
        let big = |r: &MockRoom| r.message_count == 10_000;
        big(b)
            .cmp(&big(a))
            .then(b.summary.timestamp_ms.cmp(&a.summary.timestamp_ms))
    });
    rooms
}

fn build_items(room: &MockRoom, room_index: usize) -> Vec<TimelineItem> {
    let mut rng = Rng(1000 + room_index as u64);
    let n = room.message_count;
    // Newest message is the room's last activity; walk backwards for the gaps.
    let mut stamps = Vec::with_capacity(n);
    let mut t = room.summary.timestamp_ms;
    for _ in 0..n {
        stamps.push(t);
        let gap = if rng.below(6) == 0 {
            (3 + rng.below(20)) as u64 * 3_600_000
        } else {
            (rng.below(8) as u64 + 1) * 30_000
        };
        t = t.saturating_sub(gap);
    }
    stamps.reverse();

    let mut items = Vec::with_capacity(n + n / 8 + 2);
    items.push(TimelineItem {
        id: "created".to_owned(),
        kind: TimelineItemKind::StateChange(StateChangeItem {
            sender: me(),
            timestamp_ms: stamps.first().copied().unwrap_or(0),
            change: StateChange::RoomCreated,
        }),
    });
    let mut last_day = None;
    let mut sender_idx = 0usize;
    for (i, ts) in stamps.iter().enumerate() {
        let day = ts / DAY_MS;
        if last_day != Some(day) {
            last_day = Some(day);
            items.push(TimelineItem {
                id: format!("day{i}"),
                kind: TimelineItemKind::DateDivider { timestamp_ms: *ts },
            });
        }
        // Runs of messages from the same person, so grouping shows.
        if rng.below(3) == 0 {
            sender_idx = rng.below(room.people.len() + 1);
        }
        let own = sender_idx == room.people.len();
        let sender = if own {
            me()
        } else {
            room.people[sender_idx].clone()
        };
        let mut body = sentence(&mut rng);
        if i % 97 == 5 {
            body.push_str("\nSecond line of the same message.");
        }
        // Some messages mention the user, some carry a link (preview card).
        let mention = !own && i % 31 == 9;
        if mention {
            body = format!("@Me {body}");
        }
        if i % 43 == 17 {
            body.push_str(" https://example.org/garden-guide");
        }
        let quoted = (i >= 3 && i % 13 == 5)
            .then(|| quote_source(&items, i - 3))
            .flatten();
        let mut content = media::sample_content(i)
            .or_else(|| polls::sample_content(i))
            .unwrap_or_else(|| MessageContent::Text {
                body: Text::new(body),
                html: None,
            });
        if own && let MessageContent::Poll(poll) = &mut content {
            poll.can_end = !poll.ended;
        }
        let text_message = matches!(content, MessageContent::Text { .. });
        items.push(TimelineItem {
            id: format!("m{i}"),
            kind: TimelineItemKind::Message(MessageItem {
                mentions_me: mention && text_message,
                event_id: Some(format!("$ev{i}")),
                transaction_id: None,
                sender,
                is_own: own,
                timestamp_ms: *ts,
                content,
                edited: text_message && i % 29 == 2,
                send_state: SendState::Sent,
                read_by: Vec::new(),
                reactions: media::sample_reactions(i),
                reply_to: media::sample_reply(i, quoted),
                editable: own && text_message,
                thread_replies: if text_message {
                    threads::replies_of(i)
                } else {
                    0
                },
            }),
        });
    }
    seed_receipts(&mut items, &room.people);
    items
}

/// Puts each other person's read receipt on one of the newest messages (not
/// their own), the way a server reports them: one receipt per person.
fn seed_receipts(items: &mut [TimelineItem], people: &[UserRef]) {
    let mut from_end = 0usize;
    let mut slots: Vec<usize> = Vec::new();
    for (index, item) in items.iter().enumerate().rev() {
        if matches!(item.kind, TimelineItemKind::Message(_)) {
            if from_end % 3 == 1 {
                slots.push(index);
            }
            from_end += 1;
        }
        if slots.len() >= people.len() {
            break;
        }
    }
    for (person, slot) in people.iter().zip(slots) {
        if let TimelineItemKind::Message(m) = &mut items[slot].kind
            && m.sender.user_id != person.user_id
        {
            m.read_by.push(person.user_id.clone());
        }
    }
}

/// Sender and text of generated message `index`, for quoting it in a reply.
fn quote_source(items: &[TimelineItem], index: usize) -> Option<(UserRef, String)> {
    items.iter().rev().find_map(|item| match &item.kind {
        TimelineItemKind::Message(m) if m.event_id.as_deref() == Some(&format!("$ev{index}")) => {
            match &m.content {
                MessageContent::Text { body, .. } => {
                    Some((m.sender.clone(), body.as_str().to_owned()))
                }
                _ => None,
            }
        }
        _ => None,
    })
}

impl Mock<'_> {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn login_events(&mut self) {
        self.emit(Event::Session(SessionState::LoggedIn(SessionInfo {
            user_id: MY_ID.to_owned(),
            device_id: "MOCKDEVICE".to_owned(),
            homeserver: "https://mock.invalid".to_owned(),
        })));
        self.emit(Event::Sync(SyncState::Running(SyncMode::SlidingSync)));
        self.emit_faces();
        let all = self.rooms.iter().map(|r| r.summary.clone()).collect();
        self.emit(Event::RoomList(vec![ListDiff::Reset(all)]));
        self.emit(Event::Spaces(self.spaces.clone()));
        self.chat_login_events();
    }

    /// Writes the generated avatars of everybody in the rooms and announces them.
    fn emit_faces(&mut self) {
        let mut urls: Vec<String> = self
            .rooms
            .iter()
            .flat_map(|r| r.people.iter().filter_map(|p| p.avatar_url.clone()))
            .chain(
                self.rooms
                    .iter()
                    .filter_map(|r| r.summary.avatar_url.clone()),
            )
            .collect();
        urls.sort();
        urls.dedup();
        for mxc_uri in urls {
            if let Some(path) = seed_of(&mxc_uri).and_then(|seed| self.files.face(seed)) {
                self.emit(Event::AvatarLoaded { mxc_uri, path });
            }
        }
    }

    fn room_index(&self, room_id: &str) -> Option<usize> {
        self.rooms.iter().position(|r| r.summary.room_id == room_id)
    }

    #[allow(clippy::too_many_lines)]
    fn handle(&mut self, command: Command) {
        match command {
            Command::Profile(action) => {
                match action {
                    crate::ProfileAction::Rename(name) => self.display_name = Some(name),
                    crate::ProfileAction::Picture(path) => {
                        let mxc_uri = "mxc://mock.invalid/my-avatar".to_owned();
                        self.picture = Some(mxc_uri.clone());
                        self.emit(Event::AvatarLoaded { mxc_uri, path });
                    }
                    crate::ProfileAction::RemovePicture => self.picture = None,
                    crate::ProfileAction::Load => {}
                }
                self.emit(Event::OwnProfile(Ok((
                    self.display_name.clone(),
                    self.picture.clone(),
                ))));
            }
            Command::CheckHomeserver { server } => {
                self.emit(Event::HomeserverChecked(HomeserverInfo {
                    homeserver_url: format!("https://{server}"),
                    server,
                    supports_password: true,
                    supports_oauth: true,
                    supports_registration: true,
                    supports_sso: false,
                    identity_providers: Vec::new(),
                    supports_qr_login: true,
                    supports_sliding_sync: true,
                }));
            }
            Command::LoginQr { .. } => {
                self.emit(Event::Session(SessionState::LoggingIn));
                self.start_qr(crate::QrFlow::SignIn);
            }
            Command::Qr(command) => self.handle_qr(command),
            Command::CancelLogin => {
                if self.qr.take().is_some() {
                    self.emit(Event::Session(SessionState::LoggedOut));
                }
            }
            Command::LoginPassword { .. }
            | Command::LoginBrowser { .. }
            | Command::RegisterBrowser { .. } => {
                self.emit(Event::Session(SessionState::LoggingIn));
                self.logged_in = true;
                self.login_events();
            }
            Command::Logout | Command::RemoveSession => {
                self.logged_in = false;
                self.qr = None;
                self.later.clear();
                self.open = None;
                self.emit(Event::Session(SessionState::LoggedOut));
            }
            Command::AcceptInvite { room_id } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms[i].summary.is_invite = false;
                    self.rooms[i].summary.last_message = None;
                    self.emit_set(i);
                }
            }
            Command::LeaveRoom { room_id } | Command::DeclineInvite { room_id } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms.remove(i);
                    self.emit(Event::RoomList(vec![ListDiff::Remove { index: i }]));
                }
            }
            Command::OpenRoom { room_id } => self.open_room(&room_id),
            Command::CloseRoom => {
                self.open = None;
                self.threads.open = None;
            }
            Command::BrowseSpace { space_id } => self.browse_space(&space_id),
            Command::JoinSpaceRoom { room_id, .. } => self.join_space_room(&room_id),
            Command::OpenThread {
                room_id,
                root_event_id,
            } => self.open_thread(&room_id, &root_event_id),
            Command::CloseThread => self.close_thread(),
            Command::SendThreadText { room_id, body } => self.send_thread_text(&room_id, &body),
            Command::MarkThreadAsRead { .. } => self.mark_thread_read(),
            Command::LoadThreads { room_id } => self.load_threads(&room_id),
            Command::PaginateBackwards { room_id, count } => {
                self.paginate(&room_id, usize::from(count));
            }
            Command::SetMuted { room_id, muted } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms[i].summary.is_muted = muted;
                    self.emit_set(i);
                }
            }
            Command::QuickReply { room_id, body }
                if self.open.as_ref().is_none_or(|o| o.room_id != room_id) =>
            {
                if !body.trim().is_empty() {
                    self.bump_room(
                        &room_id,
                        me(),
                        true,
                        &MessageContent::Text { body, html: None },
                        SendState::Sent,
                    );
                }
            }
            Command::QuickReply { room_id, body } | Command::SendText { room_id, body } => {
                self.send_text(&room_id, &body);
            }
            Command::RetrySend {
                room_id,
                transaction_id,
            } => self.retry(&room_id, &transaction_id),
            Command::CancelSend {
                room_id,
                transaction_id,
            } => self.cancel(&room_id, &transaction_id),
            Command::SetPinned { room_id, pinned } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms[i].summary.is_pinned = pinned;
                    self.emit_set(i);
                }
            }
            Command::SetArchived { room_id, archived } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms[i].summary.is_archived = archived;
                    self.emit_set(i);
                }
            }
            Command::SetUnread { room_id, unread } => {
                if let Some(i) = self.room_index(&room_id) {
                    self.rooms[i].summary.marked_unread = unread;
                    self.emit_set(i);
                }
            }
            Command::MarkAsRead { room_id } => {
                if let Some(i) = self.room_index(&room_id) {
                    let s = &mut self.rooms[i].summary;
                    if s.unread_messages > 0 || s.marked_unread {
                        s.unread_messages = 0;
                        s.unread_notifications = 0;
                        s.marked_unread = false;
                        self.emit_set(i);
                    }
                }
            }
            other @ (Command::SendMedia { .. }
            | Command::StartVoiceRecording
            | Command::StopVoiceRecording { .. }
            | Command::FetchMedia { .. }
            | Command::PlayVoice { .. }
            | Command::PauseVoice
            | Command::SetVoiceSpeed { .. }
            | Command::ToggleReaction { .. }
            | Command::SendReply { .. }
            | Command::EditMessage { .. }
            | Command::Redact { .. }
            | Command::Forward { .. }) => self.handle_media(other),
            other @ (Command::CreatePoll { .. }
            | Command::VotePoll { .. }
            | Command::EndPoll { .. }) => self.handle_poll(other),
            Command::Chat(command) => self.handle_chat(command),
            // Typing of the user and anything new needs no reaction.
            _ => {}
        }
    }

    fn emit_qr(&self, flow: crate::QrFlow, step: QrStep) {
        self.emit(Event::Qr(crate::QrEvent { flow, step }));
    }

    /// Shows a QR code; a fake other device scans it after 4 seconds.
    /// The code is not a real login request.
    fn start_qr(&mut self, flow: crate::QrFlow) {
        self.qr = Some(flow);
        self.emit_qr(flow, QrStep::Starting);
        if let Some(image) = crate::QrImage::encode(b"ferrolattice-mock-qr-not-a-login") {
            self.emit_qr(flow, QrStep::ShowCode(image));
        }
        self.later.push((
            Instant::now() + Duration::from_secs(4),
            Later::QrScanned(flow),
        ));
    }

    /// Fails the running QR flow like the real backend.
    fn fail_qr(&mut self, flow: crate::QrFlow, error: UserError) {
        self.qr = None;
        if flow == crate::QrFlow::SignIn {
            self.emit(Event::Error(error));
            self.emit(Event::Session(SessionState::LoggedOut));
        } else {
            self.emit_qr(flow, QrStep::Failed(error));
        }
    }

    /// Check code `00` fails, any other works.
    fn handle_qr(&mut self, command: crate::QrCommand) {
        use crate::{QrCommand, QrFlow};
        match command {
            QrCommand::LinkDevice => self.start_qr(QrFlow::LinkDevice),
            QrCommand::SubmitCheckCode { code } => {
                let Some(flow) = self.qr else { return };
                if code == 0 {
                    self.fail_qr(flow, UserError::QrWrongCode);
                } else if flow == QrFlow::SignIn {
                    self.emit_qr(
                        flow,
                        QrStep::WaitingForApproval {
                            user_code: Text::new("MOCK-1234"),
                        },
                    );
                    self.later
                        .push((Instant::now() + Duration::from_secs(3), Later::QrSync(flow)));
                } else {
                    self.emit_qr(
                        flow,
                        QrStep::ApproveInBrowser {
                            url: Text::new("https://mock.invalid/approve"),
                        },
                    );
                }
            }
            QrCommand::ConfirmApproval => {
                if let Some(flow) = self.qr {
                    self.emit_qr(flow, QrStep::SyncingSecrets);
                    self.later.push((
                        Instant::now() + Duration::from_millis(1500),
                        Later::QrDone(flow),
                    ));
                }
            }
            QrCommand::Cancel => {
                if self.qr.take() == Some(QrFlow::SignIn) {
                    self.emit(Event::Session(SessionState::LoggedOut));
                }
            }
        }
    }

    fn emit_set(&self, index: usize) {
        self.emit(Event::RoomList(vec![ListDiff::Set {
            index,
            value: self.rooms[index].summary.clone(),
        }]));
    }

    fn open_room(&mut self, room_id: &str) {
        let Some(i) = self.room_index(room_id) else {
            self.emit(Event::Error(crate::UserError::RoomNotFound));
            return;
        };
        let items = build_items(&self.rooms[i], i);
        self.emit_thumbnails();
        let from = items.len().saturating_sub(FIRST_PAGE);
        let page = items[from..].to_vec();
        self.open = Some(Open {
            room_id: room_id.to_owned(),
            items,
            loaded_from: from,
            next_txn: 0,
        });
        self.emit(Event::Timeline {
            room_id: room_id.to_owned(),
            diffs: vec![ListDiff::Reset(page)],
        });
        self.emit(Event::Pagination {
            room_id: room_id.to_owned(),
            state: if from == 0 {
                PaginationState::ReachedStart
            } else {
                PaginationState::Idle
            },
        });
        self.schedule_poll_votes(room_id);
    }

    fn paginate(&mut self, room_id: &str, count: usize) {
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            return;
        };
        if open.loaded_from == 0 {
            return;
        }
        let from = open.loaded_from.saturating_sub(count.max(10));
        let diffs: Vec<_> = open.items[from..open.loaded_from]
            .iter()
            .rev()
            .cloned()
            .map(ListDiff::PushFront)
            .collect();
        open.loaded_from = from;
        let state = if from == 0 {
            PaginationState::ReachedStart
        } else {
            PaginationState::Idle
        };
        let room_id = room_id.to_owned();
        self.emit(Event::Pagination {
            room_id: room_id.clone(),
            state: PaginationState::Loading,
        });
        self.emit(Event::Timeline {
            room_id: room_id.clone(),
            diffs,
        });
        self.emit(Event::Pagination { room_id, state });
    }

    fn after(&mut self, ms: u64, what: Later) {
        self.later
            .push((Instant::now() + Duration::from_millis(ms), what));
    }

    fn send_text(&mut self, room_id: &str, body: &Text) {
        let Some(ri) = self.room_index(room_id) else {
            return;
        };
        let ts = now_ms();
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            self.emit(Event::Error(crate::UserError::RoomNotOpen));
            return;
        };
        open.next_txn += 1;
        let txn = format!("txn{}", open.next_txn);
        let mut diffs = Vec::new();
        let last_day = open.items.iter().rev().find_map(|i| match &i.kind {
            TimelineItemKind::Message(m) => Some(m.timestamp_ms / DAY_MS),
            _ => None,
        });
        if last_day != Some(ts / DAY_MS) {
            let divider = TimelineItem {
                id: format!("day-{txn}"),
                kind: TimelineItemKind::DateDivider { timestamp_ms: ts },
            };
            open.items.push(divider.clone());
            diffs.push(ListDiff::PushBack(divider));
        }
        let item = TimelineItem {
            id: format!("local-{txn}"),
            kind: TimelineItemKind::Message(MessageItem {
                mentions_me: false,
                event_id: None,
                transaction_id: Some(txn.clone()),
                sender: me(),
                is_own: true,
                timestamp_ms: ts,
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
        open.items.push(item.clone());
        diffs.push(ListDiff::PushBack(item));
        self.emit(Event::Timeline {
            room_id: room_id.to_owned(),
            diffs,
        });
        let fail = body.to_lowercase().contains("fail");
        self.after(
            600,
            Later::SendDone {
                room_id: room_id.to_owned(),
                txn,
                fail,
            },
        );
        // Somebody answers.
        if !fail && ri % 5 != 3 {
            let user = self.rooms[ri].people[0].clone();
            self.after(
                900,
                Later::TypingStart {
                    room_id: room_id.to_owned(),
                    user: user.clone(),
                },
            );
            self.after(
                2600,
                Later::Reply {
                    room_id: room_id.to_owned(),
                    user,
                },
            );
        }
    }

    /// Replaces the local echo `txn` in the open room.
    fn update_echo(&mut self, room_id: &str, txn: &str, state: SendState, done: bool) {
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            return;
        };
        let Some(pos) = open.items.iter().rposition(|i| {
            matches!(&i.kind, TimelineItemKind::Message(m) if m.transaction_id.as_deref() == Some(txn))
        }) else {
            return;
        };
        if let TimelineItemKind::Message(m) = &mut open.items[pos].kind {
            m.send_state = state;
            if done {
                m.transaction_id = None;
                m.event_id = Some(format!("$sent-{txn}"));
            }
        }
        let value = open.items[pos].clone();
        let index = pos.saturating_sub(open.loaded_from);
        if pos >= open.loaded_from {
            self.emit(Event::Timeline {
                room_id: room_id.to_owned(),
                diffs: vec![ListDiff::Set { index, value }],
            });
        }
        if done {
            self.schedule_receipts(room_id, &format!("$sent-{txn}"));
            let kind = self.open.as_ref().map(|o| o.items[pos].kind.clone());
            if let Some(TimelineItemKind::Message(m)) = kind {
                self.bump_room(room_id, m.sender, m.is_own, &m.content, state);
            }
        }
    }

    fn retry(&mut self, room_id: &str, txn: &str) {
        self.update_echo(room_id, txn, SendState::Sending, false);
        self.after(
            600,
            Later::SendDone {
                room_id: room_id.to_owned(),
                txn: txn.to_owned(),
                fail: false,
            },
        );
    }

    fn cancel(&mut self, room_id: &str, txn: &str) {
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            return;
        };
        if let Some(pos) = open.items.iter().rposition(|i| {
            matches!(&i.kind, TimelineItemKind::Message(m) if m.transaction_id.as_deref() == Some(txn))
        }) {
            open.items.remove(pos);
            let index = pos.saturating_sub(open.loaded_from);
            self.emit(Event::Timeline {
                room_id: room_id.to_owned(),
                diffs: vec![ListDiff::Remove { index }],
            });
        }
    }

    /// Updates the preview of a room and moves it to the top of the list.
    fn bump_room(
        &mut self,
        room_id: &str,
        sender: UserRef,
        is_own: bool,
        content: &MessageContent,
        send_state: SendState,
    ) {
        let Some(i) = self.room_index(room_id) else {
            return;
        };
        let mut room = self.rooms.remove(i);
        room.summary.timestamp_ms = now_ms();
        if !is_own {
            let notify = !room.summary.is_muted;
            if self.open.as_ref().is_none_or(|o| o.room_id != room_id) {
                room.summary.unread_messages += 1;
                room.summary.unread_notifications += u64::from(notify);
            }
            if notify && let MessageContent::Text { body, .. } = content {
                self.emit(Event::Notification {
                    room_id: room_id.to_owned(),
                    sender: Text::new(
                        sender
                            .display_name
                            .as_ref()
                            .unwrap_or(&sender.user_id)
                            .as_str(),
                    ),
                    body: body.clone(),
                    mentions_me: false,
                    avatar: None,
                    sound: true,
                });
            }
        }
        room.summary.last_message = Some(LastMessage {
            sender,
            is_own,
            content: content.clone(),
            send_state,
        });
        let mut diffs = vec![ListDiff::Remove { index: i }];
        diffs.push(ListDiff::Insert {
            index: 0,
            value: room.summary.clone(),
        });
        self.rooms.insert(0, room);
        self.emit(Event::RoomList(diffs));
    }

    fn run_due(&mut self) {
        let now = Instant::now();
        let mut due = Vec::new();
        let mut i = 0;
        while i < self.later.len() {
            if self.later[i].0 <= now {
                due.push(self.later.remove(i).1);
            } else {
                i += 1;
            }
        }
        for what in due {
            match what {
                Later::SendDone { room_id, txn, fail } => {
                    if fail {
                        self.update_echo(
                            &room_id,
                            &txn,
                            SendState::Failed { will_retry: false },
                            false,
                        );
                    } else {
                        self.update_echo(&room_id, &txn, SendState::Sent, true);
                    }
                }
                Later::TypingStart { room_id, user } => self.emit(Event::Typing {
                    room_id,
                    users: vec![user],
                }),
                Later::Reply { room_id, user } => self.reply(&room_id, user),
                Later::PollVotes { room_id, rounds } => self.poll_votes(&room_id, rounds),
                Later::ThreadSent {
                    room_id,
                    root_id,
                    txn,
                } => self.thread_sent(&room_id, &root_id, &txn),
                Later::ThreadReply {
                    room_id,
                    root_id,
                    user,
                } => self.thread_reply(&room_id, &root_id, user),
                Later::Receipt {
                    room_id,
                    user_id,
                    event_id,
                } => self.move_receipt(&room_id, &user_id, &event_id),
                Later::QrScanned(flow) => {
                    if self.qr == Some(flow) {
                        self.emit_qr(flow, QrStep::EnterCheckCode);
                    }
                }
                Later::QrSync(flow) => {
                    if self.qr == Some(flow) {
                        self.emit_qr(flow, QrStep::SyncingSecrets);
                        self.later.push((
                            Instant::now() + Duration::from_millis(1500),
                            Later::QrDone(flow),
                        ));
                    }
                }
                Later::QrDone(flow) => {
                    if self.qr == Some(flow) {
                        self.qr = None;
                        self.emit_qr(flow, QrStep::Done);
                        if flow == crate::QrFlow::SignIn {
                            self.logged_in = true;
                            self.login_events();
                        }
                    }
                }
            }
        }
    }

    /// Moves `user_id`'s read receipt to message `event_id` of the open chat,
    /// emitting a `Set` for every item that changed.
    fn move_receipt(&mut self, room_id: &str, user_id: &str, event_id: &str) {
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            return;
        };
        let mut diffs = Vec::new();
        for (pos, item) in open.items.iter_mut().enumerate() {
            let TimelineItemKind::Message(m) = &mut item.kind else {
                continue;
            };
            let had = m.read_by.iter().any(|u| u == user_id);
            let gets = m.event_id.as_deref() == Some(event_id) && m.sender.user_id != user_id;
            if had && !gets {
                m.read_by.retain(|u| u != user_id);
            } else if gets && !had {
                m.read_by.push(user_id.to_owned());
            } else {
                continue;
            }
            if pos >= open.loaded_from {
                diffs.push(ListDiff::Set {
                    index: pos - open.loaded_from,
                    value: item.clone(),
                });
            }
        }
        if !diffs.is_empty() {
            self.emit(Event::Timeline {
                room_id: room_id.to_owned(),
                diffs,
            });
        }
    }

    /// People of the open chat read the newest own message one after another.
    fn schedule_receipts(&mut self, room_id: &str, event_id: &str) {
        let Some(index) = self.room_index(room_id) else {
            return;
        };
        let readers: Vec<String> = self.rooms[index]
            .people
            .iter()
            .take(4)
            .map(|p| p.user_id.clone())
            .collect();
        for (n, user_id) in readers.into_iter().enumerate() {
            self.after(
                2_500 + 2_000 * n as u64,
                Later::Receipt {
                    room_id: room_id.to_owned(),
                    user_id,
                    event_id: event_id.to_owned(),
                },
            );
        }
    }

    fn reply(&mut self, room_id: &str, user: UserRef) {
        self.emit(Event::Typing {
            room_id: room_id.to_owned(),
            users: Vec::new(),
        });
        let mut rng = Rng(now_ms());
        let content = MessageContent::Text {
            body: Text::new(sentence(&mut rng)),
            html: None,
        };
        let ts = now_ms();
        let in_open = self.open.as_mut().filter(|o| o.room_id == room_id);
        if let Some(open) = in_open {
            open.next_txn += 1;
            let item = TimelineItem {
                id: format!("reply{}", open.next_txn),
                kind: TimelineItemKind::Message(MessageItem {
                    mentions_me: false,
                    event_id: Some(format!("$reply{}", open.next_txn)),
                    transaction_id: None,
                    sender: user.clone(),
                    is_own: false,
                    timestamp_ms: ts,
                    content: content.clone(),
                    edited: false,
                    send_state: SendState::Sent,
                    read_by: Vec::new(),
                    reactions: Vec::new(),
                    reply_to: None,
                    editable: false,
                    thread_replies: 0,
                }),
            };
            open.items.push(item.clone());
            self.emit(Event::Timeline {
                room_id: room_id.to_owned(),
                diffs: vec![ListDiff::PushBack(item)],
            });
        }
        self.bump_room(room_id, user, false, &content, SendState::Sent);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{ChatCommand, ChatEvent};

    #[test]
    fn big_room_has_10000_messages_and_paginates_to_the_start() {
        let rooms = make_rooms();
        let (index, room) = rooms
            .iter()
            .enumerate()
            .find(|(_, r)| r.message_count == 10_000)
            .expect("the mock has a big room");
        let items = build_items(room, index);
        let messages = items
            .iter()
            .filter(|i| matches!(i.kind, TimelineItemKind::Message(_)))
            .count();
        assert_eq!(messages, 10_000);
        // Ids are unique, so the UI can match items across diffs.
        let mut ids: Vec<_> = items.iter().map(|i| i.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), items.len());
    }

    #[test]
    fn muted_room_and_closed_room_reply() {
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = Mock {
            events: &events,
            rooms: make_rooms(),
            open: None,
            later: Vec::new(),
            logged_in: true,
            qr: None,
            display_name: None,
            picture: None,
            files: media::Files::default(),
            voice: media::Voice::default(),
            spaces: threads::make_spaces(),
            joined_extra: Vec::new(),
            threads: threads::Threads::default(),
            people: chat::People::default(),
        };
        let room_id = mock
            .rooms
            .iter()
            .find(|r| !r.summary.is_invite)
            .expect("joined room")
            .summary
            .room_id
            .clone();
        for muted in [true, false] {
            mock.handle(Command::SetMuted {
                room_id: room_id.clone(),
                muted,
            });
            mock.reply(&room_id, user("Robin"));
            let mut notices = 0;
            while let Ok(event) = rx.try_recv() {
                if let Event::Notification { room_id: id, .. } = event {
                    assert_eq!(id, room_id);
                    notices += 1;
                }
            }
            assert_eq!(notices, i32::from(!muted));
        }
        mock.handle(Command::QuickReply {
            room_id,
            body: Text::new("answer"),
        });
        assert!(mock.open.is_none());
        assert!(
            mock.rooms[0]
                .summary
                .last_message
                .as_ref()
                .is_some_and(|m| m.is_own)
        );
    }

    #[test]
    fn mock_speaks_the_same_protocol() {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let thread = std::thread::spawn(move || run(command_rx, &event_tx));
        assert_eq!(event_rx.blocking_recv(), Some(Event::Ready));
        assert!(matches!(
            event_rx.blocking_recv(),
            Some(Event::Session(SessionState::LoggedIn(_)))
        ));
        let _ = command_tx.send(Command::Shutdown);
        thread.join().expect("mock thread ends");
        // The remaining events end with `Stopped`.
        let mut last = None;
        while let Some(event) = event_rx.blocking_recv() {
            last = Some(event);
        }
        assert_eq!(last, Some(Event::Stopped));
    }

    #[test]
    fn mock_has_nested_spaces_and_threads() {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let thread = std::thread::spawn(move || run(command_rx, &event_tx));
        let mut spaces = None;
        while spaces.is_none() {
            if let Some(Event::Spaces(list)) = event_rx.blocking_recv() {
                spaces = Some(list);
            }
        }
        let spaces = spaces.expect("spaces");
        assert!(spaces.iter().any(|s| s.depth == 1 && s.parent_id.is_some()));
        // Room 0 is in a space; its timeline has a thread root.
        let _ = command_tx.send(Command::OpenRoom {
            room_id: "!room0:mock.invalid".to_owned(),
        });
        let _ = command_tx.send(Command::LoadThreads {
            room_id: "!room0:mock.invalid".to_owned(),
        });
        let mut root = None;
        while root.is_none() {
            if let Some(Event::ThreadList { threads, .. }) = event_rx.blocking_recv() {
                root = threads.first().map(|t| t.root_id.clone());
            }
        }
        let root = root.expect("a thread");
        let _ = command_tx.send(Command::OpenThread {
            room_id: "!room0:mock.invalid".to_owned(),
            root_event_id: root,
        });
        loop {
            if let Some(Event::ThreadTimeline { diffs, .. }) = event_rx.blocking_recv() {
                let mut items = Vec::new();
                for diff in diffs {
                    diff.apply(&mut items);
                }
                assert!(items.len() >= 3, "root plus replies");
                break;
            }
        }
        let _ = command_tx.send(Command::Shutdown);
        thread.join().expect("mock thread ends");
    }

    fn test_mock(events: &mpsc::UnboundedSender<Event>) -> Mock<'_> {
        Mock {
            events,
            rooms: make_rooms(),
            open: None,
            later: Vec::new(),
            logged_in: true,
            qr: None,
            display_name: None,
            picture: None,
            files: media::Files::default(),
            voice: media::Voice::default(),
            spaces: threads::make_spaces(),
            joined_extra: Vec::new(),
            threads: threads::Threads::default(),
            people: chat::People::default(),
        }
    }

    #[test]
    fn people_have_generated_pictures() {
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = test_mock(&events);
        mock.emit_faces();
        let mut loaded = 0;
        while let Ok(event) = rx.try_recv() {
            if let Event::AvatarLoaded { mxc_uri, .. } = event {
                assert!(seed_of(&mxc_uri).is_some());
                loaded += 1;
            }
        }
        assert!(loaded > 10, "several senders have a picture, got {loaded}");
        let (a, b) = (media::face(1), media::face(400));
        assert_eq!(a.dimensions(), (96, 96));
        assert_ne!(a.as_raw(), b.as_raw(), "different people look different");
    }

    #[test]
    fn qr_sign_in_flow_runs_to_a_session() {
        use crate::{QrCommand, QrFlow};
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = test_mock(&events);
        mock.handle(Command::Logout);
        while rx.try_recv().is_ok() {}
        mock.handle(Command::LoginQr {
            server: "mock.invalid".to_owned(),
        });
        mock.handle(Command::Qr(QrCommand::SubmitCheckCode { code: 42 }));
        // Skip the waiting times.
        for _ in 0..3 {
            for entry in &mut mock.later {
                entry.0 = Instant::now();
            }
            mock.run_due();
        }
        let mut steps = Vec::new();
        let mut logged_in = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                Event::Qr(e) if e.flow == QrFlow::SignIn => steps.push(e.step),
                Event::Session(SessionState::LoggedIn(_)) => logged_in = true,
                _ => {}
            }
        }
        assert!(matches!(steps.first(), Some(QrStep::Starting)));
        assert!(steps.iter().any(|s| matches!(s, QrStep::ShowCode(_))));
        assert!(steps.iter().any(|s| matches!(s, QrStep::SyncingSecrets)));
        assert!(matches!(steps.last(), Some(QrStep::Done)));
        assert!(logged_in);
    }

    #[test]
    fn qr_wrong_check_code_fails_linking() {
        use crate::{QrCommand, QrFlow};
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = test_mock(&events);
        mock.handle(Command::Qr(QrCommand::LinkDevice));
        mock.handle(Command::Qr(QrCommand::SubmitCheckCode { code: 0 }));
        let mut failed = false;
        while let Ok(event) = rx.try_recv() {
            if let Event::Qr(e) = event {
                assert_eq!(e.flow, QrFlow::LinkDevice);
                failed |= matches!(e.step, QrStep::Failed(UserError::QrWrongCode));
            }
        }
        assert!(failed);
    }

    #[test]
    fn message_search_and_loading_history_up_to_a_hit() {
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = test_mock(&events);
        let room_id = mock.rooms[0].summary.room_id.clone();
        assert_eq!(mock.rooms[0].message_count, 10_000);
        mock.handle(Command::OpenRoom {
            room_id: room_id.clone(),
        });
        mock.handle(Command::Chat(ChatCommand::SearchMessages {
            room_id: room_id.clone(),
            query: Text::new("COFFEE cake"),
        }));
        let mut hit = None;
        while let Ok(event) = rx.try_recv() {
            if let Event::Chat(ChatEvent::MessageSearch { hits, query, .. }) = event {
                assert_eq!(query.as_str(), "COFFEE cake");
                assert!(!hits.is_empty() && hits.len() <= 100);
                assert!(
                    hits.windows(2)
                        .all(|w| w[0].timestamp_ms >= w[1].timestamp_ms)
                );
                assert!(hits.iter().all(|h| h.body.to_lowercase().contains("cake")));
                hit = hits.last().cloned();
            }
        }
        let hit = hit.expect("hits");
        mock.handle(Command::Chat(ChatCommand::LoadUntil {
            room_id: room_id.clone(),
            event_id: hit.event_id.clone(),
        }));
        let mut items = Vec::new();
        let mut loaded = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                Event::Timeline { diffs, .. } => {
                    for diff in diffs {
                        diff.apply(&mut items);
                    }
                }
                Event::Chat(ChatEvent::EventLoaded { found, .. }) => loaded = found,
                _ => {}
            }
        }
        assert!(loaded);
        assert!(items.iter().any(|i| matches!(
            &i.kind,
            TimelineItemKind::Message(m) if m.event_id.as_deref() == Some(hit.event_id.as_str())
        )));
    }

    #[test]
    fn read_receipts_move_to_the_newest_message() {
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = test_mock(&events);
        let room_id = mock.rooms[0].summary.room_id.clone();
        mock.handle(Command::OpenRoom {
            room_id: room_id.clone(),
        });
        mock.send_text(&room_id, &Text::new("hello"));
        while rx.try_recv().is_ok() {}
        mock.update_echo(&room_id, "txn1", SendState::Sent, true);
        // Three or more receipts are scheduled after the message was sent.
        let receipts = mock
            .later
            .iter()
            .filter(|(_, l)| matches!(l, Later::Receipt { .. }))
            .count();
        assert!(receipts >= 3);
        let reader = mock.rooms[0].people[0].user_id.clone();
        mock.move_receipt(&room_id, &reader, "$sent-txn1");
        let open = mock.open.as_ref().expect("open");
        let holders: Vec<_> = open
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                TimelineItemKind::Message(m) if m.read_by.contains(&reader) => m.event_id.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(holders, ["$sent-txn1"], "one receipt per person");
    }

    fn as_poll(kind: TimelineItemKind) -> crate::PollInfo {
        match kind {
            TimelineItemKind::Message(MessageItem {
                content: MessageContent::Poll(poll),
                ..
            }) => poll,
            other => unreachable!("not a poll: {other:?}"),
        }
    }

    #[test]
    fn polls_can_be_created_voted_in_and_ended() {
        let (events, mut rx) = mpsc::unbounded_channel();
        let mut mock = Mock {
            events: &events,
            rooms: make_rooms(),
            open: None,
            later: Vec::new(),
            logged_in: true,
            display_name: None,
            picture: None,
            files: media::Files::default(),
            voice: media::Voice::default(),
            spaces: threads::make_spaces(),
            joined_extra: Vec::new(),
            threads: threads::Threads::default(),
            people: chat::People::default(),
            qr: None,
        };
        let room_id = mock
            .rooms
            .iter()
            .find(|r| !r.summary.is_invite)
            .expect("joined room")
            .summary
            .room_id
            .clone();
        mock.handle(Command::OpenRoom {
            room_id: room_id.clone(),
        });
        mock.handle(Command::CreatePoll {
            room_id: room_id.clone(),
            question: Text::new("Tea or coffee?"),
            answers: vec![Text::new("Tea"), Text::new("Coffee")],
            disclosed: false,
        });
        while rx.try_recv().is_ok() {}
        let poll_of = |mock: &Mock<'_>| {
            mock.open
                .as_ref()
                .and_then(|o| o.items.last())
                .map(|item| (item.id.clone(), item.kind.clone()))
                .expect("the poll is the newest item")
        };
        let (id, kind) = poll_of(&mock);
        let poll = as_poll(kind);
        assert!(poll.can_end && !poll.ended && !poll.results_visible());
        mock.handle(Command::VotePoll {
            room_id: room_id.clone(),
            item_id: id.clone(),
            answer_id: "a2".to_owned(),
        });
        mock.handle(Command::VotePoll {
            room_id: room_id.clone(),
            item_id: id.clone(),
            answer_id: "a1".to_owned(),
        });
        let poll = as_poll(poll_of(&mock).1);
        assert_eq!(poll.voters, 1, "changing the vote keeps one voter");
        assert_eq!(
            poll.answers.iter().map(|a| a.own).collect::<Vec<_>>(),
            [true, false]
        );
        assert!(poll.answers.iter().all(|a| a.votes == 0), "results hidden");
        mock.handle(Command::EndPoll {
            room_id,
            item_id: id,
        });
        let poll = as_poll(poll_of(&mock).1);
        assert!(poll.ended && !poll.can_end && poll.results_visible());
        assert!(poll.answers[0].votes >= 1);
    }

    #[test]
    fn generated_rooms_contain_polls_and_locations() {
        let rooms = make_rooms();
        let big = rooms
            .iter()
            .position(|r| r.message_count == 10_000)
            .expect("big room");
        let items = build_items(&rooms[big], big);
        let has = |f: fn(&MessageContent) -> bool| {
            items
                .iter()
                .any(|i| matches!(&i.kind, TimelineItemKind::Message(m) if f(&m.content)))
        };
        assert!(has(
            |c| matches!(c, MessageContent::Poll(p) if p.disclosed && !p.ended)
        ));
        assert!(has(
            |c| matches!(c, MessageContent::Poll(p) if !p.disclosed && !p.ended)
        ));
        assert!(has(|c| matches!(c, MessageContent::Poll(p) if p.ended)));
        assert!(has(|c| matches!(c, MessageContent::Location(_))));
        assert!(has(|c| matches!(c, MessageContent::LiveLocation)));
    }
}

//! Core structs -> Slint rows. Only plain data conversion, no UI logic.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
};

use ferrolattice_core::{
    LocationInfo, MediaInfo, MediaKind, MembershipChange, MessageContent, MessageItem, PollInfo,
    ReplyPreview, RoomSummary, SendState, SpaceChild, SpaceSummary, StateChange, ThreadEntry,
    TimelineItem, TimelineItemKind, UserRef, UtdReason,
};
use slint::{Image, ModelRc, SharedString, VecModel};

use crate::{
    PollAnswerRow, ReactionChip, RoomRow, SpaceChildRow, SpaceRow, ThreadRow, TimelineRow,
    format::{self, Day},
    media,
};

/// Most message thumbnails kept in the lookup table (rows keep their own).
const MAX_THUMBS: usize = 256;

/// Decoded avatar images by `mxc://` URI, and the thumbnails of media
/// messages by their file's `mxc://` URI.
#[derive(Default)]
pub struct Avatars {
    images: HashMap<String, Image>,
    thumbs: HashMap<String, Image>,
    thumb_order: VecDeque<String>,
    /// Files that were downloaded (their cards show "show in folder").
    pub downloaded: HashSet<String>,
}

impl Avatars {
    pub fn insert(&mut self, mxc: &str, path: &Path) -> Option<Image> {
        let image = Image::load_from_path(path).ok()?;
        self.images.insert(mxc.to_owned(), image.clone());
        Some(image)
    }

    pub fn get(&self, mxc: Option<&str>) -> Option<Image> {
        self.images.get(mxc?).cloned()
    }

    pub fn clear(&mut self) {
        self.images.clear();
        self.thumbs.clear();
        self.thumb_order.clear();
        self.downloaded.clear();
    }

    /// Loads a message thumbnail (at most 360 px, so decoding is cheap).
    pub fn insert_thumb(&mut self, source: &str, path: &Path) -> Option<Image> {
        let image = Image::load_from_path(path).ok()?;
        if self
            .thumbs
            .insert(source.to_owned(), image.clone())
            .is_none()
        {
            self.thumb_order.push_back(source.to_owned());
            if self.thumb_order.len() > MAX_THUMBS
                && let Some(oldest) = self.thumb_order.pop_front()
            {
                self.thumbs.remove(&oldest);
            }
        }
        Some(image)
    }

    pub fn thumb(&self, source: &str) -> Option<Image> {
        self.thumbs.get(source).cloned()
    }

    pub fn resolve(&mut self, mxc: Option<&str>, path: Option<&Path>) -> Option<Image> {
        if let Some(image) = self.get(mxc) {
            return Some(image);
        }
        let path = path?;
        match mxc {
            Some(mxc) => self.insert(mxc, path),
            None => Image::load_from_path(path).ok(),
        }
    }
}

/// Per-room data kept next to the rows.
pub struct RoomMeta {
    pub avatar_url: Option<String>,
    pub timestamp_ms: u64,
}

/// Per-item data kept next to the timeline rows.
pub struct TimelineMeta {
    /// `Some(sender, outgoing)` for messages; they group with equal neighbors.
    pub message: Option<(String, bool)>,
    pub avatar_url: Option<String>,
    /// `mxc://` URI of the file of a media message (thumbnail key).
    pub media_source: Option<String>,
    /// Event ID of the message if it starts a thread.
    pub thread_root: Option<String>,
    /// Users whose read receipt is on this message (without the sender).
    pub read_by: Vec<String>,
    /// `send-state` the converter produced, and the one the row shows now.
    pub base_tick: i32,
    pub tick: i32,
    /// "+N" shown after the readers.
    pub readers_more: i32,
    /// The readers shown under the row: (user ID, picture was available).
    pub readers_shown: Vec<(String, bool)>,
}

impl TimelineMeta {
    /// Meta of a divider or system line.
    fn other() -> Self {
        Self {
            message: None,
            avatar_url: None,
            media_source: None,
            thread_root: None,
            read_by: Vec::new(),
            base_tick: 0,
            tick: 0,
            readers_more: 0,
            readers_shown: Vec::new(),
        }
    }
}

/// What the read receipts of a timeline say about one message.
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    /// `send-state` to show: an own, sent message becomes 3 (read) once
    /// anybody but the sender has a receipt on it or on a later message.
    pub tick: i32,
    /// The people whose receipt sits on this very message (without the
    /// sender and the user).
    pub readers: Vec<String>,
}

/// Receipts for all items (`None` for dividers and system lines).
pub fn plan_receipts(meta: &[TimelineMeta], own: &str) -> Vec<Option<Receipt>> {
    let mut seen_reader = false;
    let mut plan: Vec<Option<Receipt>> = meta
        .iter()
        .rev()
        .map(|m| {
            let (sender, outgoing) = m.message.as_ref()?;
            let readers: Vec<String> = m
                .read_by
                .iter()
                .filter(|user| user.as_str() != own && user != &sender)
                .cloned()
                .collect();
            seen_reader |= !readers.is_empty();
            let tick = match m.base_tick {
                0 if *outgoing && seen_reader => 3,
                other => other,
            };
            Some(Receipt { tick, readers })
        })
        .collect();
    plan.reverse();
    plan
}

/// One or two capital letters from a name.
pub fn initials(name: &str) -> String {
    let name = name.trim_start_matches(['@', '#', '!']);
    let mut letters = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| w.chars().next())
        .flat_map(char::to_uppercase);
    let mut out = String::new();
    out.extend(letters.next());
    out.extend(letters.next());
    if out.is_empty() {
        out.push('?');
    }
    out
}

/// A stable number 0..8 for an ID, picks the avatar color.
pub fn color_index(id: &str) -> i32 {
    let hash = id
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    i32::try_from(hash % 8).unwrap_or(0)
}

/// Display name, else the part of the Matrix ID before the colon.
pub fn user_name(user: &UserRef) -> String {
    user.display_name
        .as_deref()
        .filter(|n| !n.is_empty())
        .map_or_else(
            || {
                user.user_id
                    .trim_start_matches('@')
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            },
            str::to_owned,
        )
}

fn send_state(state: SendState, read: bool) -> i32 {
    match state {
        SendState::Sending => 1,
        SendState::Failed { .. } => 2,
        _ if read => 3,
        _ => 0,
    }
}

fn clamp_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// (text, kind) for the room list preview, see `RoomRow.preview-kind`.
pub fn preview(content: &MessageContent) -> (String, i32) {
    match content {
        MessageContent::Text { body, .. }
        | MessageContent::Emote { body }
        | MessageContent::Notice { body } => (clamp_chars(&body.replace('\n', " "), 120), 0),
        MessageContent::Media { info, .. } => (
            String::new(),
            match info.kind {
                MediaKind::Image | MediaKind::Sticker => 1,
                MediaKind::Video => 6,
                MediaKind::Audio | MediaKind::Voice => 7,
                _ => 8,
            },
        ),
        MessageContent::Redacted => (String::new(), 2),
        MessageContent::UnableToDecrypt { .. } => (String::new(), 3),
        MessageContent::Poll(poll) => (clamp_chars(&poll.question.replace('\n', " "), 120), 11),
        MessageContent::Location(_) => (String::new(), 12),
        MessageContent::LiveLocation => (String::new(), 13),
        _ => (String::new(), 4),
    }
}

pub fn room_row(room: &RoomSummary, avatars: &mut Avatars) -> (RoomRow, RoomMeta) {
    let image = avatars.resolve(room.avatar_url.as_deref(), room.avatar_path.as_deref());
    let (preview_text, preview_kind, is_own, state) = if room.is_invite {
        (
            room.inviter.as_ref().map(user_name).unwrap_or_default(),
            10,
            false,
            0,
        )
    } else if let Some(last) = &room.last_message {
        let (text, kind) = preview(&last.content);
        (text, kind, last.is_own, send_state(last.send_state, false))
    } else {
        (String::new(), 5, false, 0)
    };
    let (time, time_kind) = if room.timestamp_ms == 0 {
        (String::new(), 0)
    } else {
        match format::day_of(room.timestamp_ms, format::today()) {
            Day::Today => (format::clock(room.timestamp_ms), 0),
            Day::Yesterday => (String::new(), 1),
            Day::Other => (format::date(room.timestamp_ms), 0),
        }
    };
    let unread = if room.is_invite {
        0
    } else {
        room.unread_notifications
            .max(room.unread_messages)
            .max(u64::from(room.marked_unread))
    };
    let row = RoomRow {
        id: room.room_id.as_str().into(),
        name: room.name.as_str().into(),
        initials: initials(&room.name).into(),
        color_index: color_index(&room.room_id),
        has_avatar: image.is_some(),
        avatar: image.unwrap_or_default(),
        preview: preview_text.into(),
        preview_kind,
        is_own,
        send_state: state,
        time: time.into(),
        time_kind,
        unread: i32::try_from(unread).unwrap_or(i32::MAX),
        muted: room.is_muted,
        pinned: room.is_pinned,
        archived: room.is_archived,
        invite: room.is_invite,
        direct: room.is_direct,
        draft: false,
    };
    (
        row,
        RoomMeta {
            avatar_url: room.avatar_url.clone(),
            timestamp_ms: room.timestamp_ms,
        },
    )
}

fn blank_row(item: &TimelineItem) -> TimelineRow {
    TimelineRow {
        kind: 2,
        id: item.id.as_str().into(),
        sender: SharedString::new(),
        initials: SharedString::new(),
        color_index: 0,
        avatar: Image::default(),
        has_avatar: false,
        text: SharedString::new(),
        text_kind: 0,
        block_kind: 0,
        poll_answers: ModelRc::default(),
        poll_disclosed: false,
        poll_ended: false,
        poll_can_end: false,
        poll_voters: 0,
        poll_max: 1,
        loc_coords: SharedString::new(),
        loc_url: SharedString::new(),
        time: SharedString::new(),
        outgoing: false,
        send_state: 0,
        first_in_group: true,
        last_in_group: true,
        show_sender: false,
        transaction_id: SharedString::new(),
        date_kind: 0,
        system_kind: 0,
        utd_reason: 0,
        sender_trust: 0,
        event_id: SharedString::new(),
        media_kind: 0,
        thumb: Image::default(),
        has_thumb: false,
        media_width: 0,
        media_height: 0,
        file_name: SharedString::new(),
        file_size: SharedString::new(),
        duration: SharedString::new(),
        duration_ms: 0,
        wave_path: SharedString::new(),
        upload_progress: -1,
        file_state: 0,
        edited: false,
        can_edit: false,
        can_delete: false,
        can_reply: false,
        can_copy: false,
        reply_kind: 0,
        reply_sender: SharedString::new(),
        reply_text: SharedString::new(),
        reply_media: 0,
        reply_event_id: SharedString::new(),
        reactions: ModelRc::default(),
        readers: ModelRc::default(),
        readers_more: 0,
        thread_replies: 0,
        thread_unread: false,
        mentions_me: false,
        link_url: SharedString::new(),
        link_title: SharedString::new(),
        link_description: SharedString::new(),
        link_site: SharedString::new(),
        link_image: Image::default(),
        link_has_image: false,
    }
}

/// The code the UI uses for a kind of media (`TimelineRow.media-kind`).
pub fn media_code(kind: MediaKind) -> i32 {
    match kind {
        MediaKind::Image => 1,
        MediaKind::Video => 2,
        MediaKind::Audio => 3,
        MediaKind::Voice => 4,
        MediaKind::Sticker => 6,
        _ => 5,
    }
}

/// Fills the media fields of a row from the message's details.
fn media_fields(row: &mut TimelineRow, info: &MediaInfo, avatars: &Avatars) {
    row.media_kind = media_code(info.kind);
    let thumb = avatars.thumb(&info.source);
    row.has_thumb = thumb.is_some();
    row.thumb = thumb.unwrap_or_default();
    row.media_width = i32::try_from(info.width.unwrap_or(0)).unwrap_or(0);
    row.media_height = i32::try_from(info.height.unwrap_or(0)).unwrap_or(0);
    row.file_name = info.file_name.as_str().into();
    row.file_size = info.size.map(format::size).unwrap_or_default().into();
    row.duration_ms = i32::try_from(info.duration_ms.unwrap_or(0)).unwrap_or(0);
    row.duration = info
        .duration_ms
        .map(format::duration)
        .unwrap_or_default()
        .into();
    if info.kind == MediaKind::Voice {
        row.wave_path = media::wave_path(&info.waveform).into();
    }
    row.upload_progress = info.upload_progress.map_or(-1, i32::from);
    row.file_state = i32::from(avatars.downloaded.contains(&info.source)) * 2;
}

fn reply_fields(row: &mut TimelineRow, reply: &ReplyPreview) {
    row.reply_event_id = reply.event_id.as_str().into();
    match &reply.sender {
        Some(sender) => {
            row.reply_kind = 1;
            row.reply_sender = user_name(sender).into();
            row.reply_text = clamp_chars(&reply.body.replace('\n', " "), 140).into();
            row.reply_media = reply.media.map_or(0, media_code);
        }
        None => row.reply_kind = 2,
    }
}

fn message_row(base: TimelineRow, m: &MessageItem, group: bool, avatars: &Avatars) -> TimelineRow {
    let name = user_name(&m.sender);
    let (text, text_kind) = match &m.content {
        MessageContent::Text { body, .. } => (body.as_str().to_owned(), 0),
        MessageContent::Emote { body } => (body.as_str().to_owned(), 1),
        MessageContent::Notice { body } => (body.as_str().to_owned(), 2),
        // Media shows only its caption as text.
        MessageContent::Media { info, .. } => (
            info.caption
                .as_ref()
                .map(|c| c.as_str().to_owned())
                .unwrap_or_default(),
            0,
        ),
        MessageContent::Redacted => (String::new(), 4),
        MessageContent::UnableToDecrypt { .. } => (String::new(), 5),
        MessageContent::Poll(poll) => (poll.question.as_str().to_owned(), 7),
        MessageContent::Location(location) => (location.description.as_str().to_owned(), 7),
        MessageContent::LiveLocation => (String::new(), 7),
        _ => (String::new(), 6),
    };
    let utd_reason = match &m.content {
        MessageContent::UnableToDecrypt { reason } => utd_code(*reason),
        _ => 0,
    };
    let image = avatars.get(m.sender.avatar_url.as_deref());
    let live = !matches!(m.content, MessageContent::Redacted);
    let link_url = if text_kind == 0 {
        first_link(&text).unwrap_or_default()
    } else {
        ""
    };
    let mut row = TimelineRow {
        mentions_me: m.mentions_me,
        link_url: link_url.into(),
        thread_replies: i32::try_from(m.thread_replies).unwrap_or(i32::MAX),
        can_edit: m.editable,
        can_delete: m.is_own && live,
        can_reply: m.event_id.is_some() && live,
        can_copy: !text.is_empty(),
        event_id: m.event_id.clone().unwrap_or_default().into(),
        edited: m.edited,
        reactions: ModelRc::new(VecModel::from(
            m.reactions
                .iter()
                .map(|r| ReactionChip {
                    key: r.key.as_str().into(),
                    count: i32::try_from(r.count).unwrap_or(i32::MAX),
                    own: r.own,
                })
                .collect::<Vec<_>>(),
        )),
        kind: 0,
        initials: initials(&name).into(),
        color_index: color_index(&m.sender.user_id),
        sender: name.into(),
        has_avatar: image.is_some(),
        avatar: image.unwrap_or_default(),
        text: text.into(),
        text_kind,
        time: format::clock(m.timestamp_ms).into(),
        outgoing: m.is_own,
        send_state: send_state(m.send_state, m.is_own && !m.read_by.is_empty()),
        show_sender: group && !m.is_own,
        transaction_id: m.transaction_id.clone().unwrap_or_default().into(),
        utd_reason,
        ..base
    };
    if let MessageContent::Media { info, .. } = &m.content {
        media_fields(&mut row, info, avatars);
    }
    match &m.content {
        MessageContent::Poll(poll) => poll_fields(&mut row, poll),
        MessageContent::Location(location) => location_fields(&mut row, location),
        MessageContent::LiveLocation => row.block_kind = 3,
        _ => {}
    }
    if let Some(reply) = &m.reply_to {
        reply_fields(&mut row, reply);
    }
    row
}

/// Fills the poll fields: shares of the votes and the winner.
fn poll_fields(row: &mut TimelineRow, poll: &PollInfo) {
    row.block_kind = 1;
    row.poll_disclosed = poll.disclosed;
    row.poll_ended = poll.ended;
    row.poll_can_end = poll.can_end;
    row.poll_voters = i32::try_from(poll.voters).unwrap_or(i32::MAX);
    row.poll_max = i32::try_from(poll.max_selections).unwrap_or(1);
    let total: u32 = poll.answers.iter().map(|a| a.votes).sum();
    let top = poll.answers.iter().map(|a| a.votes).max().unwrap_or(0);
    let visible = poll.results_visible();
    row.poll_answers = ModelRc::new(VecModel::from(
        poll.answers
            .iter()
            .map(|answer| PollAnswerRow {
                id: answer.id.as_str().into(),
                text: answer.text.as_str().into(),
                votes: i32::try_from(answer.votes).unwrap_or(i32::MAX),
                share: if visible && total > 0 {
                    // Counts are small; the share only sizes a bar.
                    #[allow(clippy::cast_precision_loss)]
                    {
                        answer.votes as f32 / total as f32
                    }
                } else {
                    0.0
                },
                own: answer.own,
                leader: visible && top > 0 && answer.votes == top,
            })
            .collect::<Vec<_>>(),
    ));
}

/// Signed decimal degrees from millionths: `-127758` becomes `-0.127758`.
fn degrees(e6: i32) -> String {
    let sign = if e6 < 0 { "-" } else { "" };
    let magnitude = e6.unsigned_abs();
    format!(
        "{sign}{}.{:06}",
        magnitude / 1_000_000,
        magnitude % 1_000_000
    )
}

/// Fills the location fields.
fn location_fields(row: &mut TimelineRow, location: &LocationInfo) {
    let latitude = degrees(location.latitude_e6);
    let longitude = degrees(location.longitude_e6);
    row.block_kind = 2;
    row.loc_coords = format!("{latitude}, {longitude}").into();
    // Only the coordinates leave the app, and only when the user clicks.
    row.loc_url = format!(
        "https://www.openstreetmap.org/?mlat={latitude}&mlon={longitude}#map=16/{latitude}/{longitude}"
    )
    .into();
}

/// The first `http(s)://` link of a text, without trailing punctuation.
pub fn first_link(text: &str) -> Option<&str> {
    text.match_indices("http").find_map(|(start, _)| {
        let rest = &text[start..];
        if !rest.starts_with("https://") && !rest.starts_with("http://") {
            return None;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"'))
            .unwrap_or(rest.len());
        let link = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'', ']']);
        url::Url::parse(link)
            .ok()
            .filter(|url| url.username().is_empty() && url.password().is_none())
            .map(|_| link)
    })
}

/// `TimelineRow.utd-reason`, see `SecurityTexts.utd-short` in security.slint.
fn utd_code(reason: UtdReason) -> i32 {
    match reason {
        UtdReason::SentBeforeJoined => 1,
        UtdReason::NeedsVerification => 2,
        UtdReason::NeedsBackup => 3,
        UtdReason::Withheld => 4,
        UtdReason::SenderNotTrusted => 5,
        _ => 0,
    }
}

fn system_kind(change: &StateChange) -> (i32, Option<&UserRef>) {
    match change {
        StateChange::Membership { user, change } => (
            match change {
                MembershipChange::Joined => 1,
                MembershipChange::Left | MembershipChange::InviteRejected => 2,
                MembershipChange::Invited => 3,
                MembershipChange::Kicked | MembershipChange::InviteRevoked => 4,
                MembershipChange::Banned => 5,
                _ => 99,
            },
            Some(user),
        ),
        StateChange::Profile { user, .. } => (15, Some(user)),
        StateChange::RoomCreated => (10, None),
        StateChange::RoomName { .. } => (11, None),
        StateChange::RoomTopic => (12, None),
        StateChange::RoomAvatar => (13, None),
        StateChange::EncryptionEnabled => (14, None),
        _ => (99, None),
    }
}

/// Converts a timeline item. `group` is true in rooms with several people.
/// The group flags (`first-in-group`, ...) are set later from the neighbors.
pub fn timeline_row(
    item: &TimelineItem,
    group: bool,
    avatars: &Avatars,
) -> (TimelineRow, TimelineMeta) {
    let base = blank_row(item);
    match &item.kind {
        TimelineItemKind::Message(m) => (
            message_row(base, m, group, avatars),
            TimelineMeta {
                message: Some((m.sender.user_id.clone(), m.is_own)),
                avatar_url: m.sender.avatar_url.clone(),
                media_source: match &m.content {
                    MessageContent::Media { info, .. } => Some(info.source.clone()),
                    _ => None,
                },
                thread_root: m.event_id.clone().filter(|_| m.thread_replies > 0),
                read_by: m.read_by.clone(),
                base_tick: send_state(m.send_state, false),
                tick: send_state(m.send_state, m.is_own && !m.read_by.is_empty()),
                readers_more: 0,
                readers_shown: Vec::new(),
            },
        ),
        TimelineItemKind::DateDivider { timestamp_ms } => {
            let day = format::day_of(*timestamp_ms, format::today());
            (
                TimelineRow {
                    kind: 1,
                    date_kind: match day {
                        Day::Today => 1,
                        Day::Yesterday => 2,
                        Day::Other => 0,
                    },
                    text: format::date(*timestamp_ms).into(),
                    ..base
                },
                TimelineMeta::other(),
            )
        }
        TimelineItemKind::StateChange(s) => {
            let (kind, subject) = system_kind(&s.change);
            let who = user_name(subject.unwrap_or(&s.sender));
            (
                TimelineRow {
                    kind: 2,
                    system_kind: kind,
                    sender: who.into(),
                    ..base
                },
                TimelineMeta::other(),
            )
        }
        TimelineItemKind::TimelineStart => (TimelineRow { kind: 3, ..base }, TimelineMeta::other()),
        // The read marker and future kinds show as a small line.
        _ => (
            TimelineRow {
                kind: 2,
                system_kind: 20,
                ..base
            },
            TimelineMeta::other(),
        ),
    }
}

#[allow(clippy::fn_params_excessive_bools)]
/// A space of the space bar. `level` and `expanded` come from the fold state.
pub fn space_row(
    space: &SpaceSummary,
    avatars: &mut Avatars,
    has_children: bool,
    expanded: bool,
    selected: bool,
    unread: bool,
) -> SpaceRow {
    let image = avatars.resolve(space.avatar_url.as_deref(), space.avatar_path.as_deref());
    SpaceRow {
        id: space.room_id.as_str().into(),
        name: space.name.as_str().into(),
        initials: initials(&space.name).into(),
        color_index: color_index(&space.room_id),
        has_avatar: image.is_some(),
        avatar: image.unwrap_or_default(),
        level: i32::from(space.depth),
        has_children,
        expanded,
        selected,
        unread,
    }
}

/// A chat or sub-space in the browse dialog.
pub fn space_child_row(child: &SpaceChild, avatars: &Avatars, joining: bool) -> SpaceChildRow {
    let image = avatars.get(child.avatar_url.as_deref());
    SpaceChildRow {
        id: child.room_id.as_str().into(),
        name: child.name.as_str().into(),
        initials: initials(&child.name).into(),
        color_index: color_index(&child.room_id),
        has_avatar: image.is_some(),
        avatar: image.unwrap_or_default(),
        topic: clamp_chars(
            &child.topic.clone().unwrap_or_default().replace('\n', " "),
            120,
        )
        .into(),
        members: i32::try_from(child.member_count).unwrap_or(i32::MAX),
        joined: child.joined,
        joining,
        suggested: child.suggested,
        is_space: child.is_space,
    }
}

/// An entry of the thread list.
pub fn thread_row(entry: &ThreadEntry, avatars: &Avatars) -> ThreadRow {
    let image = avatars.get(entry.root_sender.avatar_url.as_deref());
    let (root_text, root_kind) = preview(&entry.root);
    let (latest_text, latest_kind) = entry.latest.as_ref().map_or((String::new(), 5), preview);
    let (time, time_kind) = match format::day_of(entry.timestamp_ms, format::today()) {
        Day::Today => (format::clock(entry.timestamp_ms), 0),
        Day::Yesterday => (String::new(), 1),
        Day::Other => (format::date(entry.timestamp_ms), 0),
    };
    let name = user_name(&entry.root_sender);
    ThreadRow {
        id: entry.root_id.as_str().into(),
        initials: initials(&name).into(),
        color_index: color_index(&entry.root_sender.user_id),
        sender: name.into(),
        has_avatar: image.is_some(),
        avatar: image.unwrap_or_default(),
        root_text: root_text.into(),
        root_kind,
        replies: i32::try_from(entry.replies).unwrap_or(i32::MAX),
        latest_sender: entry
            .latest_sender
            .as_ref()
            .map(user_name)
            .unwrap_or_default()
            .into(),
        latest_text: latest_text.into(),
        latest_kind,
        time: time.into(),
        time_kind,
        unread: entry.unread,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_link_of_a_text() {
        assert_eq!(
            first_link("see https://example.org/a?b=1. and http://x.y"),
            Some("https://example.org/a?b=1")
        );
        assert_eq!(
            first_link("(http://example.org/x)"),
            Some("http://example.org/x")
        );
        assert_eq!(first_link("no link https:// here"), None);
        assert_eq!(first_link("plain"), None);
    }

    #[test]
    fn initials_of_names() {
        assert_eq!(initials("Alex Meyer"), "AM");
        assert_eq!(initials("alex"), "A");
        assert_eq!(initials("@bot:example.org"), "BE");
        assert_eq!(initials("   "), "?");
    }

    #[test]
    fn color_index_is_stable_and_in_range() {
        let a = color_index("!room:example.org");
        assert_eq!(a, color_index("!room:example.org"));
        assert!((0..8).contains(&a));
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    fn message(sender: &str, outgoing: bool, base_tick: i32, read_by: &[&str]) -> TimelineMeta {
        TimelineMeta {
            message: Some((sender.to_owned(), outgoing)),
            avatar_url: None,
            media_source: None,
            thread_root: None,
            read_by: read_by.iter().map(|u| (*u).to_owned()).collect(),
            base_tick,
            tick: base_tick,
            readers_more: 0,
            readers_shown: Vec::new(),
        }
    }

    #[test]
    fn a_receipt_marks_everything_before_it_as_read() {
        let meta = vec![
            message("@me:x", true, 0, &[]),
            message("@bob:x", false, 0, &[]),
            message("@me:x", true, 0, &["@bob:x"]),
            message("@me:x", true, 0, &[]),
        ];
        let plan = plan_receipts(&meta, "@me:x");
        let ticks: Vec<_> = plan.iter().map(|p| p.as_ref().map(|r| r.tick)).collect();
        // The newest own message is not read yet; the ones up to the receipt are.
        assert_eq!(ticks, [Some(3), Some(0), Some(3), Some(0)]);
        assert_eq!(
            plan[2].as_ref().map(|r| r.readers.clone()),
            Some(vec!["@bob:x".to_owned()])
        );
    }

    #[test]
    fn own_receipts_do_not_count_and_sending_stays_a_clock() {
        let meta = vec![
            message("@me:x", true, 1, &[]),
            message("@bob:x", false, 0, &["@me:x"]),
            message("@me:x", true, 0, &["@bob:x"]),
        ];
        let plan = plan_receipts(&meta, "@me:x");
        assert_eq!(plan[0].as_ref().map(|r| r.tick), Some(1));
        assert_eq!(
            plan[1].as_ref().map(|r| (r.tick, r.readers.len())),
            Some((0, 0))
        );
        assert_eq!(plan[2].as_ref().map(|r| r.tick), Some(3));
    }

    #[test]
    fn non_messages_have_no_receipt() {
        let mut divider = message("@me:x", true, 0, &[]);
        divider.message = None;
        assert_eq!(plan_receipts(&[divider], "@me:x"), [None]);
    }
}

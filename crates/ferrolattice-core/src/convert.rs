//! Conversion of SDK types into the plain UI structs of [`crate::message`].

use matrix_sdk::{
    Room, RoomState,
    ruma::{
        MilliSecondsSinceUnixEpoch, UserId,
        events::{StateEventContentChange, room::message::MessageType},
    },
};
use matrix_sdk_ui::{
    eyeball_im::VectorDiff,
    timeline::{
        self, AnyOtherStateEventContentChange, EventSendState, EventTimelineItem, LatestEventValue,
        MsgLikeKind, PollState, Profile, TimelineDetails, TimelineItemContent, VirtualTimelineItem,
    },
};

use std::collections::HashSet;

use crate::{
    LastMessage, ListDiff, LocationInfo, MembershipChange, MessageContent, MessageItem, PollAnswer,
    PollInfo, Reaction, ReplyPreview, RoomSummary, SendState, StateChange, StateChangeItem, Text,
    TimelineItem, TimelineItemKind, UserRef, media,
};

pub(crate) fn millis(timestamp: MilliSecondsSinceUnixEpoch) -> u64 {
    u64::from(timestamp.0)
}

/// Maps an SDK `VectorDiff` 1:1 onto a [`ListDiff`].
pub(crate) fn list_diff<T: Clone, U>(
    diff: VectorDiff<T>,
    mut f: impl FnMut(T) -> U,
) -> ListDiff<U> {
    match diff {
        VectorDiff::Append { values } => ListDiff::Append(values.into_iter().map(f).collect()),
        VectorDiff::Clear => ListDiff::Clear,
        VectorDiff::PushFront { value } => ListDiff::PushFront(f(value)),
        VectorDiff::PushBack { value } => ListDiff::PushBack(f(value)),
        VectorDiff::PopFront => ListDiff::PopFront,
        VectorDiff::PopBack => ListDiff::PopBack,
        VectorDiff::Insert { index, value } => ListDiff::Insert {
            index,
            value: f(value),
        },
        VectorDiff::Set { index, value } => ListDiff::Set {
            index,
            value: f(value),
        },
        VectorDiff::Remove { index } => ListDiff::Remove { index },
        VectorDiff::Truncate { length } => ListDiff::Truncate { length },
        VectorDiff::Reset { values } => ListDiff::Reset(values.into_iter().map(f).collect()),
    }
}

pub(crate) fn user_ref(user_id: &UserId, profile: &TimelineDetails<Profile>) -> UserRef {
    let (display_name, avatar_url) = match profile {
        TimelineDetails::Ready(profile) => (
            profile.display_name.clone(),
            profile.avatar_url.as_ref().map(ToString::to_string),
        ),
        _ => (None, None),
    };
    UserRef {
        user_id: user_id.to_string(),
        display_name,
        avatar_url,
    }
}

fn send_state(state: Option<&EventSendState>) -> SendState {
    match state {
        None | Some(EventSendState::Sent { .. }) => SendState::Sent,
        Some(EventSendState::NotSentYet { .. }) => SendState::Sending,
        Some(EventSendState::SendingFailed { is_recoverable, .. }) => SendState::Failed {
            will_retry: *is_recoverable,
        },
    }
}

/// Converts message-like content; `None` for state events.
pub(crate) fn message_content(
    content: &TimelineItemContent,
    own: Option<&UserId>,
) -> Option<(MessageContent, bool)> {
    let TimelineItemContent::MsgLike(msg_like) = content else {
        return match content {
            TimelineItemContent::FailedToParseMessageLike { event_type, .. } => Some((
                MessageContent::Unsupported {
                    event_type: event_type.to_string(),
                },
                false,
            )),
            TimelineItemContent::CallInvite | TimelineItemContent::RtcNotification { .. } => {
                Some((
                    MessageContent::Unsupported {
                        event_type: "m.call".to_owned(),
                    },
                    false,
                ))
            }
            _ => None,
        };
    };
    Some(match &msg_like.kind {
        MsgLikeKind::Message(message) => {
            let converted = match message.msgtype() {
                MessageType::Text(text) => MessageContent::Text {
                    body: Text::new(text.body.clone()),
                    html: text
                        .formatted
                        .as_ref()
                        .filter(|formatted| {
                            formatted.format
                                == matrix_sdk::ruma::events::room::message::MessageFormat::Html
                        })
                        .map(|formatted| Text::new(formatted.body.clone())),
                },
                MessageType::Emote(emote) => MessageContent::Emote {
                    body: Text::new(emote.body.clone()),
                },
                MessageType::Notice(notice) => MessageContent::Notice {
                    body: Text::new(notice.body.clone()),
                },
                MessageType::Image(_)
                | MessageType::Video(_)
                | MessageType::Audio(_)
                | MessageType::File(_) => media::from_message_type(message.msgtype()).map_or_else(
                    || MessageContent::Unsupported {
                        event_type: message.msgtype().msgtype().to_owned(),
                    },
                    |request| MessageContent::Media {
                        body: request.body,
                        info: request.info,
                    },
                ),
                MessageType::Location(location) => location_content(location),
                other => MessageContent::Unsupported {
                    event_type: other.msgtype().to_owned(),
                },
            };
            (converted, message.is_edited())
        }
        MsgLikeKind::Sticker(_) => (
            media::from_content(content).map_or_else(
                || MessageContent::Unsupported {
                    event_type: "m.sticker".to_owned(),
                },
                |request| MessageContent::Media {
                    body: request.body,
                    info: request.info,
                },
            ),
            false,
        ),
        MsgLikeKind::Redacted => (MessageContent::Redacted, false),
        MsgLikeKind::UnableToDecrypt(encrypted) => (
            MessageContent::UnableToDecrypt {
                reason: crate::crypto::utd_reason(encrypted),
            },
            false,
        ),
        MsgLikeKind::Poll(state) => (poll_content(state, own), state.is_edit()),
        MsgLikeKind::Other(other) => (
            MessageContent::Unsupported {
                event_type: other.event_type().to_string(),
            },
            false,
        ),
        MsgLikeKind::LiveLocation(_) => (MessageContent::LiveLocation, false),
    })
}

/// Converts the aggregated state of a poll. Per-answer votes are left out
/// (0) while an undisclosed poll runs, so the UI cannot leak them.
fn poll_content(state: &PollState, own: Option<&UserId>) -> MessageContent {
    use matrix_sdk::ruma::events::poll::start::PollKind;
    let result = state.results();
    let ended = result.end_time.is_some();
    let disclosed = matches!(result.kind, PollKind::Disclosed);
    let visible = disclosed || ended;
    let mut people = HashSet::new();
    let answers = result
        .answers
        .iter()
        .map(|answer| {
            let votes = result.votes.get(&answer.id).map_or(&[][..], Vec::as_slice);
            people.extend(votes.iter());
            PollAnswer {
                id: answer.id.clone(),
                text: Text::new(answer.text.clone()),
                votes: if visible {
                    u32::try_from(votes.len()).unwrap_or(u32::MAX)
                } else {
                    0
                },
                own: own.is_some_and(|own| votes.iter().any(|voter| voter == own)),
            }
        })
        .collect();
    MessageContent::Poll(PollInfo {
        question: Text::new(result.question.clone()),
        answers,
        disclosed,
        ended,
        max_selections: u32::try_from(result.max_selections).unwrap_or(1).max(1),
        voters: u32::try_from(people.len()).unwrap_or(u32::MAX),
        can_end: false,
    })
}

/// Converts an `m.location` message; unparsable positions stay unsupported.
fn location_content(
    location: &matrix_sdk::ruma::events::room::message::LocationMessageEventContent,
) -> MessageContent {
    match parse_geo_uri(&location.geo_uri) {
        Some((latitude_e6, longitude_e6)) => MessageContent::Location(LocationInfo {
            latitude_e6,
            longitude_e6,
            // The body is a fallback text; senders often put the plain
            // coordinates or "Location" in it.
            description: Text::new(if location.body.contains("geo:") {
                String::new()
            } else {
                location.body.clone()
            }),
        }),
        None => MessageContent::Unsupported {
            event_type: "m.location".to_owned(),
        },
    }
}

/// Parses `geo:LAT,LON[,ALT][;params]` (RFC 5870) into millionths of degrees.
pub(crate) fn parse_geo_uri(uri: &str) -> Option<(i32, i32)> {
    let rest = uri.get(..4).filter(|p| p.eq_ignore_ascii_case("geo:"))?;
    let rest = &uri[rest.len()..];
    let coordinates = rest.split([';', '?']).next()?;
    let mut parts = coordinates.split(',');
    let latitude: f64 = parts.next()?.trim().parse().ok()?;
    let longitude: f64 = parts.next()?.trim().parse().ok()?;
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return None;
    }
    // Both are in range, so the casts cannot overflow.
    #[allow(clippy::cast_possible_truncation)]
    Some((
        (latitude * 1e6).round() as i32,
        (longitude * 1e6).round() as i32,
    ))
}

fn membership_change(change: Option<timeline::MembershipChange>) -> MembershipChange {
    use timeline::MembershipChange as M;
    match change {
        Some(M::Joined | M::InvitationAccepted | M::KnockAccepted) => MembershipChange::Joined,
        Some(M::Left | M::KnockRetracted) => MembershipChange::Left,
        Some(M::Invited) => MembershipChange::Invited,
        Some(M::InvitationRejected | M::KnockDenied) => MembershipChange::InviteRejected,
        Some(M::InvitationRevoked) => MembershipChange::InviteRevoked,
        Some(M::Kicked) => MembershipChange::Kicked,
        Some(M::Banned | M::KickedAndBanned) => MembershipChange::Banned,
        Some(M::Unbanned) => MembershipChange::Unbanned,
        Some(M::Knocked) => MembershipChange::Knocked,
        _ => MembershipChange::Other,
    }
}

fn state_change(content: &TimelineItemContent) -> StateChange {
    match content {
        TimelineItemContent::MembershipChange(change) => StateChange::Membership {
            user: UserRef {
                user_id: change.user_id().to_string(),
                display_name: change.display_name(),
                avatar_url: change.avatar_url().map(|url| url.to_string()),
            },
            change: membership_change(change.change()),
        },
        TimelineItemContent::ProfileChange(change) => StateChange::Profile {
            user: UserRef {
                user_id: change.user_id().to_string(),
                ..UserRef::default()
            },
            new_display_name: change
                .displayname_change()
                .and_then(|change| change.new.clone()),
            avatar_changed: change.avatar_url_change().is_some(),
        },
        TimelineItemContent::OtherState(state) => match state.content() {
            AnyOtherStateEventContentChange::RoomCreate(_) => StateChange::RoomCreated,
            AnyOtherStateEventContentChange::RoomName(change) => StateChange::RoomName {
                name: match change {
                    StateEventContentChange::Original { content, .. } => {
                        Some(content.name.clone()).filter(|name| !name.is_empty())
                    }
                    StateEventContentChange::Redacted(_) => None,
                },
            },
            AnyOtherStateEventContentChange::RoomTopic(_) => StateChange::RoomTopic,
            AnyOtherStateEventContentChange::RoomAvatar(_) => StateChange::RoomAvatar,
            AnyOtherStateEventContentChange::RoomEncryption(_) => StateChange::EncryptionEnabled,
            other => StateChange::Other {
                event_type: other.event_type().to_string(),
            },
        },
        other => StateChange::Other {
            event_type: other.event_type_str().unwrap_or_default(),
        },
    }
}

/// Reactions per emoji with counts, in order of first appearance.
fn reactions(event: &EventTimelineItem, own: &UserId) -> Vec<Reaction> {
    event
        .reactions()
        .iter()
        .filter(|(_, senders)| !senders.is_empty())
        .map(|(key, senders)| Reaction {
            key: key.clone(),
            count: u32::try_from(senders.len()).unwrap_or(u32::MAX),
            own: senders.contains_key(own),
        })
        .collect()
}

/// The quote shown above a reply.
fn reply_preview(content: &TimelineItemContent) -> Option<ReplyPreview> {
    let TimelineItemContent::MsgLike(msg_like) = content else {
        return None;
    };
    let reply = msg_like.in_reply_to.as_ref()?;
    let event_id = reply.event_id.to_string();
    let TimelineDetails::Ready(embedded) = &reply.event else {
        return Some(ReplyPreview {
            event_id,
            sender: None,
            body: Text::new(String::new()),
            media: None,
        });
    };
    let sender = user_ref(&embedded.sender, &embedded.sender_profile);
    let (body, media) = match message_content(&embedded.content, None) {
        Some((
            MessageContent::Text { body, .. }
            | MessageContent::Emote { body }
            | MessageContent::Notice { body },
            _,
        )) => (body, None),
        Some((MessageContent::Media { info, .. }, _)) => {
            (Text::new(info.file_name), Some(info.kind))
        }
        Some((MessageContent::Poll(poll), _)) => (poll.question, None),
        _ => (Text::new(String::new()), None),
    };
    Some(ReplyPreview {
        event_id,
        sender: Some(sender),
        body: Text::new(body.as_str().chars().take(200).collect::<String>()),
        media,
    })
}

/// Replies of the thread the message starts, 0 if it starts none.
fn thread_replies(content: &TimelineItemContent) -> u32 {
    match content {
        TimelineItemContent::MsgLike(msg_like) => msg_like
            .thread_summary
            .as_ref()
            .map_or(0, |summary| summary.num_replies),
        _ => 0,
    }
}

fn event_item(event: &EventTimelineItem, own: &UserId) -> TimelineItemKind {
    let sender = user_ref(event.sender(), event.sender_profile());
    let timestamp_ms = millis(event.timestamp());
    match message_content(event.content(), Some(own)) {
        Some((mut content, edited)) => {
            if let MessageContent::Media { info, .. } = &mut content
                && let Some(EventSendState::NotSentYet {
                    progress: Some(progress),
                }) = event.send_state()
            {
                let total = progress.progress.total.max(1);
                info.upload_progress =
                    u8::try_from(progress.progress.current.min(total) * 100 / total).ok();
            }
            if let MessageContent::Poll(poll) = &mut content {
                poll.can_end = event.is_own() && !poll.ended && event.event_id().is_some();
            }
            let sender_id = event.sender();
            let read_by = event
                .read_receipts()
                .keys()
                .filter(|user| *user != sender_id)
                .map(ToString::to_string)
                .collect();
            let mentions_me = event.is_highlighted()
                || event
                    .content()
                    .as_message()
                    .and_then(|message| message.mentions())
                    .is_some_and(|mentions| mentions.user_ids.contains(own));
            TimelineItemKind::Message(MessageItem {
                mentions_me,
                reactions: reactions(event, own),
                reply_to: reply_preview(event.content()),
                editable: event.is_editable(),
                thread_replies: thread_replies(event.content()),
                event_id: event.event_id().map(ToString::to_string),
                transaction_id: event.transaction_id().map(ToString::to_string),
                sender,
                is_own: event.is_own(),
                timestamp_ms,
                content,
                edited,
                send_state: send_state(event.send_state()),
                read_by,
            })
        }
        None => TimelineItemKind::StateChange(StateChangeItem {
            sender,
            timestamp_ms,
            change: state_change(event.content()),
        }),
    }
}

/// Converts one SDK timeline item.
pub(crate) fn timeline_item(item: &timeline::TimelineItem, own: &UserId) -> TimelineItem {
    let kind = match item.kind() {
        timeline::TimelineItemKind::Event(event) => event_item(event, own),
        timeline::TimelineItemKind::Virtual(VirtualTimelineItem::DateDivider(timestamp)) => {
            TimelineItemKind::DateDivider {
                timestamp_ms: millis(*timestamp),
            }
        }
        timeline::TimelineItemKind::Virtual(VirtualTimelineItem::ReadMarker) => {
            TimelineItemKind::ReadMarker
        }
        timeline::TimelineItemKind::Virtual(VirtualTimelineItem::TimelineStart) => {
            TimelineItemKind::TimelineStart
        }
    };
    TimelineItem {
        id: item.unique_id().0.clone(),
        kind,
    }
}

/// Builds the room list entry of `room`. Avatar paths are filled in later by
/// the caller.
pub(crate) async fn room_summary(room: &Room, is_muted: bool) -> RoomSummary {
    use matrix_sdk_ui::timeline::RoomExt as _;

    let name = match room.cached_display_name() {
        Some(name) => name.to_string(),
        None => room
            .display_name()
            .await
            .map_or_else(|_| room.room_id().to_string(), |name| name.to_string()),
    };
    let is_invite = room.state() == RoomState::Invited;
    let mut inviter = None;
    let mut last_message = None;
    match room.latest_event().await {
        LatestEventValue::Remote {
            sender,
            is_own,
            profile,
            content,
            ..
        } => {
            if let Some((content, _)) = message_content(&content, None) {
                last_message = Some(LastMessage {
                    sender: user_ref(&sender, &profile),
                    is_own,
                    content,
                    send_state: SendState::Sent,
                });
            }
        }
        LatestEventValue::Local {
            sender,
            profile,
            content,
            state,
            ..
        } => {
            if let Some((content, _)) = message_content(&content, None) {
                last_message = Some(LastMessage {
                    sender: user_ref(&sender, &profile),
                    is_own: true,
                    content,
                    send_state: match state {
                        timeline::LatestEventValueLocalState::IsSending => SendState::Sending,
                        timeline::LatestEventValueLocalState::HasBeenSent => SendState::Sent,
                        timeline::LatestEventValueLocalState::CannotBeSent => {
                            SendState::Failed { will_retry: false }
                        }
                    },
                });
            }
        }
        LatestEventValue::RemoteInvite {
            inviter: Some(inviter_id),
            inviter_profile,
            ..
        } => inviter = Some(user_ref(&inviter_id, &inviter_profile)),
        _ => {}
    }

    let encryption = room.encryption_state();
    RoomSummary {
        room_id: room.room_id().to_string(),
        name,
        avatar_url: room.avatar_url().map(|url| url.to_string()),
        avatar_path: None,
        is_invite,
        inviter,
        is_direct: room.is_direct().await.unwrap_or(false),
        is_encrypted: (!encryption.is_unknown()).then(|| encryption.is_encrypted()),
        unread_messages: room.num_unread_messages(),
        unread_mentions: room.num_unread_mentions(),
        unread_notifications: room.num_unread_notifications(),
        marked_unread: room.is_marked_unread(),
        is_muted,
        is_pinned: room.is_favourite(),
        is_archived: room
            .tags()
            .await
            .ok()
            .flatten()
            .is_some_and(|tags| tags.contains_key(&crate::room_list::archive_tag())),
        last_message,
        timestamp_ms: room.latest_event_timestamp().map_or(0, millis),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geo_uris_are_parsed_into_microdegrees() {
        assert_eq!(
            parse_geo_uri("geo:51.507351,-0.127758"),
            Some((51_507_351, -127_758))
        );
        assert_eq!(
            parse_geo_uri("GEO:48.8,2.29,35;u=20"),
            Some((48_800_000, 2_290_000))
        );
        assert_eq!(parse_geo_uri("geo:91,0"), None);
        assert_eq!(parse_geo_uri("geo:1,181"), None);
        assert_eq!(parse_geo_uri("geo:abc"), None);
        assert_eq!(parse_geo_uri("https://example.org"), None);
    }

    #[test]
    fn vector_diffs_map_one_to_one() {
        let diff = list_diff(
            VectorDiff::Insert {
                index: 2,
                value: 21,
            },
            |v: i32| v * 2,
        );
        assert_eq!(
            diff,
            ListDiff::Insert {
                index: 2,
                value: 42
            }
        );
        let diff = list_diff(
            VectorDiff::Reset {
                values: [1, 2].into_iter().collect(),
            },
            |v: i32| v + 1,
        );
        assert_eq!(diff, ListDiff::Reset(vec![2, 3]));
        assert_eq!(
            list_diff(VectorDiff::<i32>::Truncate { length: 3 }, |v| v),
            ListDiff::Truncate { length: 3 }
        );
    }

    #[test]
    fn send_states() {
        assert_eq!(send_state(None), SendState::Sent);
        assert_eq!(
            send_state(Some(&EventSendState::NotSentYet { progress: None })),
            SendState::Sending
        );
    }

    #[test]
    fn membership_mapping() {
        use timeline::MembershipChange as M;
        assert_eq!(
            membership_change(Some(M::InvitationAccepted)),
            MembershipChange::Joined
        );
        assert_eq!(membership_change(None), MembershipChange::Other);
    }
}

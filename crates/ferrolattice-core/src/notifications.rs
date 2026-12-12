//! Desktop notifications follow the SDK's push-rule evaluation for both sync modes.
use std::collections::VecDeque;

use matrix_sdk::{
    Client, Room, RoomState,
    deserialized_responses::RawAnySyncOrStrippedTimelineEvent,
    notification_settings::{IsEncrypted, IsOneToOne, RoomNotificationMode},
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedUserId,
        events::{
            AnySyncMessageLikeEvent, AnySyncTimelineEvent,
            room::message::{MessageType, Relation, RoomMessageEventContent},
        },
        push::Action,
    },
};
use tokio::sync::mpsc;

use crate::{
    CoreError, Event, Text, UserError,
    avatars::Avatars,
    backend::{EventSink, Task},
};

/// The client's notification callback has no removal guard. Capture only a
/// bounded sender there, never an avatar cache (it owns a clone of Client).
/// Dropping the session aborts the receiver and discards any pending previews.
pub(crate) async fn listen(client: &Client, avatars: Avatars, events: EventSink) -> Task {
    let (tx, mut rx) = mpsc::channel(64);
    let since = MilliSecondsSinceUnixEpoch::now();
    client
        .register_notification_handler(move |notice, room, _| {
            if notice.actions.iter().any(Action::should_notify)
                && let RawAnySyncOrStrippedTimelineEvent::Sync(raw) = notice.event
                && let Ok(event) = raw.deserialize()
                // On reconnect, leave older activity in the unread counts.
                && u64::from(MilliSecondsSinceUnixEpoch::now().as_secs())
                    .saturating_sub(u64::from(event.origin_server_ts().as_secs())) <= 60
                && room.state() == RoomState::Joined
                && let Some(mut message) = incoming(&event, room.own_user_id(), since)
            {
                message.mentions_me |= notice.actions.iter().any(Action::is_highlight);
                let sound = notice.actions.iter().any(|a| a.sound().is_some());
                let _ = tx.try_send((room, message, sound));
            }
            async {}
        })
        .await;

    Task::spawn(async move {
        let mut recent = VecDeque::new();
        while let Some((room, message, sound)) = rx.recv().await {
            if recent.contains(&message.id) {
                continue;
            }
            if recent.len() == 512 {
                recent.pop_front();
            }
            recent.push_back(message.id);
            let member = room
                .get_member_no_sync(&message.sender)
                .await
                .ok()
                .flatten();
            let sender = member
                .as_ref()
                .and_then(|m| m.display_name())
                .unwrap_or(message.sender.as_str());
            let avatar = match member.as_ref().and_then(|m| m.avatar_url()) {
                Some(url) => avatars.get(url.as_str()).await,
                None => None,
            };
            events.emit(Event::Notification {
                room_id: room.room_id().to_string(),
                sender: Text::new(sender),
                body: message.body,
                mentions_me: message.mentions_me,
                avatar,
                sound,
            });
        }
    })
}

struct Incoming {
    id: OwnedEventId,
    sender: OwnedUserId,
    body: Text,
    mentions_me: bool,
}

fn incoming(
    event: &AnySyncTimelineEvent,
    me: &matrix_sdk::ruma::UserId,
    since: MilliSecondsSinceUnixEpoch,
) -> Option<Incoming> {
    if event.sender() == me || event.origin_server_ts() < since {
        return None;
    }
    let AnySyncTimelineEvent::MessageLike(event) = event else {
        return None;
    };
    let (body, mentions_me) = match event {
        AnySyncMessageLikeEvent::RoomMessage(message) => {
            let content = &message.as_original()?.content;
            if matches!(content.relates_to, Some(Relation::Replacement(_)))
                || matches!(content.msgtype, MessageType::VerificationRequest(_))
            {
                return None;
            }
            (
                Text::new(content.body().chars().take(512).collect::<String>()),
                content
                    .mentions
                    .as_ref()
                    .is_some_and(|m| m.user_ids.contains(me)),
            )
        }
        AnySyncMessageLikeEvent::RoomEncrypted(message) if message.as_original().is_some() => {
            (Text::default(), false)
        }
        _ => return None,
    };
    Some(Incoming {
        id: event.event_id().to_owned(),
        sender: event.sender().to_owned(),
        body,
        mentions_me,
    })
}

pub(crate) async fn quick_reply(room: &Room, body: &Text) -> Result<(), CoreError> {
    if room.state() != RoomState::Joined || body.trim().is_empty() {
        return Err(UserError::SendFailed.into());
    }
    room.send(RoomMessageEventContent::text_plain(body.as_str()))
        .await
        .map_err(|_| UserError::SendFailed)?;
    Ok(())
}

pub(crate) async fn set_muted(room: &Room, muted: bool) -> Result<(), CoreError> {
    if room.state() != RoomState::Joined {
        return Err(UserError::RoomNotFound.into());
    }
    let settings = room.client().notification_settings().await;
    if muted {
        settings
            .set_room_notification_mode(room.room_id(), RoomNotificationMode::Mute)
            .await
    } else {
        let encrypted = room.latest_encryption_state().await?.is_encrypted();
        settings
            .unmute_room(
                room.room_id(),
                IsEncrypted::from(encrypted),
                IsOneToOne::from(room.active_members_count() == 2),
            )
            .await
    }
    .map_err(|_| UserError::Unknown)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::{UInt, user_id};

    #[test]
    fn ignore_history_and_own_echoes() -> Result<(), serde_json::Error> {
        let event: AnySyncTimelineEvent = serde_json::from_value(serde_json::json!({
            "event_id": "$push",
            "type": "m.room.message",
            "sender": "@sender:example.org",
            "origin_server_ts": 1000,
            "content": { "msgtype": "m.text", "body": "private text" }
        }))?;
        let me = user_id!("@me:example.org");
        let sender = user_id!("@sender:example.org");
        let at = |ms: u32| MilliSecondsSinceUnixEpoch(UInt::from(ms));
        assert!(incoming(&event, me, at(1001)).is_none());
        assert!(incoming(&event, sender, at(999)).is_none());
        assert!(incoming(&event, me, at(999)).is_some_and(|m| m.body.as_str() == "private text"));
        Ok(())
    }

    #[test]
    fn debug_omits_preview_and_sender() {
        let event = Event::Notification {
            room_id: "!abc:example.org".to_owned(),
            sender: Text::new("hidden sender"),
            body: Text::new("hidden message"),
            avatar: None,
            sound: true,
            mentions_me: true,
        };
        assert!(!format!("{event:?}").contains("hidden"));
    }
}

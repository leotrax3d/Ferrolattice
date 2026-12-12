//! The room list: sliding sync via the SDK's `RoomListService`, or our own
//! sorted list for the classic-sync fallback. Both emit [`Event::RoomList`]
//! with incremental [`ListDiff`]s.

use std::{
    cmp::Ordering,
    collections::{BTreeSet, HashMap, HashSet},
    pin::pin,
    sync::Arc,
};

use futures_util::StreamExt as _;
use matrix_sdk::{
    Client, Room, RoomState,
    notification_settings::{NotificationSettings, RoomNotificationMode},
    ruma::{
        OwnedRoomId, RoomId,
        events::tag::{TagEvent, TagInfo, TagName},
    },
};
use matrix_sdk_ui::{
    RoomListService,
    room_list_service::filters::{
        new_filter_all, new_filter_non_left, new_filter_not, new_filter_space,
    },
};
use tokio::sync::{broadcast, mpsc};

use crate::{Event, ListDiff, RoomSummary, avatars::Avatars, backend::EventSink, convert};

/// Rooms per page of the sliding-sync list. All of them stay loaded; the
/// summaries are small (a few hundred bytes each).
const PAGE_SIZE: usize = 10_000;

pub(crate) fn archive_tag() -> TagName {
    TagName::from("u.ferrolattice.archived")
}

pub(crate) async fn set_tag(
    room: &Room,
    tag: TagName,
    enabled: bool,
) -> Result<(), crate::CoreError> {
    if enabled {
        room.set_tag(tag, TagInfo::default()).await?;
    } else {
        room.remove_tag(tag).await?;
    }
    Ok(())
}

// The SDK updates its tag store before dispatching room account data events.
fn watch_tags(
    client: &Client,
    tx: mpsc::UnboundedSender<OwnedRoomId>,
) -> matrix_sdk::event_handler::EventHandlerDropGuard {
    let handle = client.add_event_handler(move |_: TagEvent, room: Room| {
        let tx = tx.clone();
        async move {
            let _ = tx.send(room.room_id().to_owned());
        }
    });
    client.event_handler_drop_guard(handle)
}

/// Builds the summary of `room` including a cached avatar path (or starts
/// the avatar download).
async fn summary(room: &Room, avatars: &Avatars, settings: &NotificationSettings) -> RoomSummary {
    let mode = settings
        .get_user_defined_room_notification_mode(room.room_id())
        .await;
    let mut summary = convert::room_summary(room, mode == Some(RoomNotificationMode::Mute)).await;
    if let Some(url) = &summary.avatar_url {
        summary.avatar_path = avatars.get(url).await;
    }
    summary
}

/// Runs the sliding-sync room list until the service stops.
pub(crate) async fn run_sliding(
    service: Arc<RoomListService>,
    avatars: Avatars,
    events: EventSink,
) -> Result<(), crate::CoreError> {
    let client = service.client();
    let (tag_tx, mut tag_updates) = mpsc::unbounded_channel();
    let _tag_guard = watch_tags(client, tag_tx);
    let all_rooms = service.all_rooms().await?;
    let (stream, controller) = all_rooms.entries_with_dynamic_adapters(PAGE_SIZE);
    controller.set_filter(Box::new(new_filter_all(vec![
        Box::new(new_filter_non_left()),
        Box::new(new_filter_not(Box::new(new_filter_space()))),
    ])));
    let mut stream = pin!(stream);
    // Account-data changes can arrive without any room timeline update.
    // Keep just the IDs and mute flags to address affected rows by index.
    let settings = client.notification_settings().await;
    let mut rule_updates = settings.subscribe_to_changes();
    let mut shown: Vec<(String, bool)> = Vec::new();
    loop {
        let diffs = tokio::select! {
            next = stream.next() => match next {
                Some(diffs) => diffs,
                None => break,
            },
            Some(id) = tag_updates.recv() => {
                if let Some((index, (_, muted))) =
                    shown.iter_mut().enumerate().find(|(_, (existing, _))| existing == id.as_str())
                    && let Some(room) = client.get_room(&id)
                {
                    let value = summary(&room, &avatars, &settings).await;
                    *muted = value.is_muted;
                    if !events.emit(Event::RoomList(vec![ListDiff::Set { index, value }])) {
                        break;
                    }
                }
                continue;
            }
            result = rule_updates.recv() => {
                if matches!(result, Err(broadcast::error::RecvError::Closed)) {
                    break;
                }
                let mut updates = Vec::new();
                for (index, (id, muted)) in shown.iter_mut().enumerate() {
                    let Ok(id) = <&RoomId>::try_from(id.as_str()) else { continue };
                    let mode = settings.get_user_defined_room_notification_mode(id).await;
                    if *muted != (mode == Some(RoomNotificationMode::Mute))
                        && let Some(room) = service.client().get_room(id)
                    {
                        let value = summary(&room, &avatars, &settings).await;
                        *muted = value.is_muted;
                        updates.push(ListDiff::Set { index, value });
                    }
                }
                if !updates.is_empty() && !events.emit(Event::RoomList(updates)) {
                    break;
                }
                continue;
            }
        };
        let mut converted = Vec::with_capacity(diffs.len());
        for diff in diffs {
            let value = convert_diff(diff, &avatars, &settings).await;
            value
                .clone()
                .map(|row| (row.room_id, row.is_muted))
                .apply(&mut shown);
            converted.push(value);
        }
        if !events.emit(Event::RoomList(converted)) {
            break;
        }
    }
    Ok(())
}

async fn convert_diff(
    diff: matrix_sdk_ui::eyeball_im::VectorDiff<matrix_sdk_ui::room_list_service::RoomListItem>,
    avatars: &Avatars,
    settings: &NotificationSettings,
) -> ListDiff<RoomSummary> {
    // Building a summary is async, so first map to rooms, then fill in.
    let diff = convert::list_diff(
        diff,
        matrix_sdk_ui::room_list_service::RoomListItem::into_inner,
    );
    match diff {
        ListDiff::Append(rooms) => ListDiff::Append(summaries(&rooms, avatars, settings).await),
        ListDiff::Reset(rooms) => ListDiff::Reset(summaries(&rooms, avatars, settings).await),
        ListDiff::PushFront(room) => ListDiff::PushFront(summary(&room, avatars, settings).await),
        ListDiff::PushBack(room) => ListDiff::PushBack(summary(&room, avatars, settings).await),
        ListDiff::Insert { index, value } => ListDiff::Insert {
            index,
            value: summary(&value, avatars, settings).await,
        },
        ListDiff::Set { index, value } => ListDiff::Set {
            index,
            value: summary(&value, avatars, settings).await,
        },
        ListDiff::Clear => ListDiff::Clear,
        ListDiff::PopFront => ListDiff::PopFront,
        ListDiff::PopBack => ListDiff::PopBack,
        ListDiff::Remove { index } => ListDiff::Remove { index },
        ListDiff::Truncate { length } => ListDiff::Truncate { length },
    }
}

async fn summaries(
    rooms: &[Room],
    avatars: &Avatars,
    settings: &NotificationSettings,
) -> Vec<RoomSummary> {
    let mut out = Vec::with_capacity(rooms.len());
    for room in rooms {
        out.push(summary(room, avatars, settings).await);
    }
    out
}

/// Classic-sync room list: rebuilds the summaries of changed rooms, sorts
/// and emits the difference to the previous list.
pub(crate) async fn run_classic(
    client: Client,
    mut changed: mpsc::UnboundedReceiver<Vec<OwnedRoomId>>,
    avatars: Avatars,
    events: EventSink,
) {
    let mut notable = client.room_info_notable_update_receiver();
    let (tag_tx, mut tag_updates) = mpsc::unbounded_channel();
    let _tag_guard = watch_tags(&client, tag_tx);
    let settings = client.notification_settings().await;
    let mut rule_updates = settings.subscribe_to_changes();
    let mut cache: HashMap<OwnedRoomId, RoomSummary> = HashMap::new();
    let mut shown: Vec<RoomSummary> = Vec::new();
    let mut first = true;

    loop {
        let mut dirty: BTreeSet<OwnedRoomId> = BTreeSet::new();
        if first {
            first = false;
        } else {
            tokio::select! {
                result = rule_updates.recv() => match result {
                    Err(broadcast::error::RecvError::Closed) => break,
                    _ => cache.clear(),
                },
                Some(id) = tag_updates.recv() => { dirty.insert(id); },
                ids = changed.recv() => match ids {
                    Some(ids) => dirty.extend(ids),
                    None => break,
                },
                update = notable.recv() => match update {
                    Ok(update) => { dirty.insert(update.room_id); }
                    Err(broadcast::error::RecvError::Lagged(_)) => cache.clear(),
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
            // Coalesce bursts (one sync response touches many rooms).
            while let Ok(ids) = changed.try_recv() {
                dirty.extend(ids);
            }
            while let Ok(id) = tag_updates.try_recv() {
                dirty.insert(id);
            }
            while let Ok(update) = notable.try_recv() {
                dirty.insert(update.room_id);
            }
        }

        let rooms: Vec<Room> = client
            .rooms()
            .into_iter()
            .filter(|room| {
                matches!(room.state(), RoomState::Joined | RoomState::Invited) && !room.is_space()
            })
            .collect();
        let present: HashSet<OwnedRoomId> =
            rooms.iter().map(|room| room.room_id().to_owned()).collect();
        cache.retain(|id, _| present.contains(id));
        for room in &rooms {
            let id = room.room_id().to_owned();
            if dirty.contains(&id) || !cache.contains_key(&id) {
                let summary = summary(room, &avatars, &settings).await;
                cache.insert(id, summary);
            }
        }

        let mut next: Vec<RoomSummary> = cache.values().cloned().collect();
        sort_rooms(&mut next);
        let diffs = diff_lists(&shown, &next);
        shown = next;
        if !diffs.is_empty() && !events.emit(Event::RoomList(diffs)) {
            break;
        }
    }
}

/// Newest activity first, invites first among equal times, then by name.
pub(crate) fn sort_rooms(rooms: &mut [RoomSummary]) {
    rooms.sort_by(|a, b| {
        b.timestamp_ms
            .cmp(&a.timestamp_ms)
            .then_with(|| b.is_invite.cmp(&a.is_invite))
            .then_with(|| compare_names(&a.name, &b.name))
            .then_with(|| a.room_id.cmp(&b.room_id))
    });
}

fn compare_names(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase())
}

/// Diffs that turn `old` into `new` (matched by room ID). Falls back to a
/// single [`ListDiff::Reset`] when that is shorter.
pub(crate) fn diff_lists(old: &[RoomSummary], new: &[RoomSummary]) -> Vec<ListDiff<RoomSummary>> {
    if old.is_empty() {
        return if new.is_empty() {
            Vec::new()
        } else {
            vec![ListDiff::Reset(new.to_vec())]
        };
    }
    let new_ids: HashSet<&str> = new.iter().map(|room| room.room_id.as_str()).collect();
    let mut current: Vec<&RoomSummary> = old.iter().collect();
    let mut diffs = Vec::new();

    for index in (0..current.len()).rev() {
        if !new_ids.contains(current[index].room_id.as_str()) {
            current.remove(index);
            diffs.push(ListDiff::Remove { index });
        }
    }
    for (index, room) in new.iter().enumerate() {
        if current
            .get(index)
            .is_some_and(|existing| existing.room_id == room.room_id)
        {
            if current[index] != room {
                current[index] = room;
                diffs.push(ListDiff::Set {
                    index,
                    value: room.clone(),
                });
            }
            continue;
        }
        if let Some(offset) = current
            .iter()
            .skip(index + 1)
            .position(|existing| existing.room_id == room.room_id)
        {
            let from = index + 1 + offset;
            current.remove(from);
            diffs.push(ListDiff::Remove { index: from });
        }
        current.insert(index, room);
        diffs.push(ListDiff::Insert {
            index,
            value: room.clone(),
        });
    }
    if current.len() > new.len() {
        diffs.push(ListDiff::Truncate { length: new.len() });
    }

    if diffs.len() > new.len() {
        vec![ListDiff::Reset(new.to_vec())]
    } else {
        diffs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(id: &str, timestamp_ms: u64) -> RoomSummary {
        RoomSummary {
            room_id: id.to_owned(),
            name: id.to_owned(),
            avatar_url: None,
            avatar_path: None,
            is_invite: false,
            inviter: None,
            is_direct: false,
            is_encrypted: Some(false),
            unread_messages: 0,
            unread_mentions: 0,
            unread_notifications: 0,
            marked_unread: false,
            is_muted: false,
            is_pinned: false,
            is_archived: false,
            last_message: None,
            timestamp_ms,
        }
    }

    fn check(old: &[RoomSummary], new: &[RoomSummary]) -> usize {
        let diffs = diff_lists(old, new);
        let count = diffs.len();
        let mut list = old.to_vec();
        for diff in diffs {
            diff.apply(&mut list);
        }
        assert_eq!(list, new);
        count
    }

    #[test]
    fn sorts_by_recent_activity_then_name() {
        let mut rooms = vec![room("b", 1), room("a", 1), room("c", 5)];
        sort_rooms(&mut rooms);
        let ids: Vec<_> = rooms.iter().map(|r| r.room_id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "b"]);
    }

    #[test]
    fn diff_handles_moves_inserts_removals_and_updates() {
        let old = vec![room("a", 3), room("b", 2), room("c", 1), room("d", 0)];
        // "c" got a new message and moves to the top, "b" left, "e" is new.
        let mut c = room("c", 9);
        c.unread_messages = 1;
        let new = vec![c, room("a", 3), room("e", 1), room("d", 0)];
        assert!(check(&old, &new) <= new.len());

        // Only an update in place: one Set.
        let mut updated = old.clone();
        updated[1].unread_messages = 4;
        assert_eq!(check(&old, &updated), 1);
        assert_eq!(check(&old, &old), 0);
    }

    #[test]
    fn diff_edge_cases() {
        let some = vec![room("a", 1), room("b", 0)];
        assert_eq!(check(&[], &some), 1);
        check(&some, &[]);
        check(&some, &[room("b", 0), room("a", 1)]);
        assert_eq!(diff_lists(&[], &[]).len(), 0);
    }
}

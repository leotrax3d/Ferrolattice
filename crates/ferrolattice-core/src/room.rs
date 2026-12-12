//! The open room: its timeline, typing notifications and pagination.
//!
//! Only one room is open at a time, so only one timeline is kept in memory;
//! closing the room drops it.

use std::{
    collections::HashSet,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use futures_util::StreamExt as _;
use matrix_sdk::{
    Client, Room,
    event_handler::EventHandlerDropGuard,
    ruma::{
        OwnedRoomId, OwnedTransactionId, OwnedUserId, RoomId,
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::room::message::RoomMessageEventContent,
    },
};
use matrix_sdk_ui::{
    RoomListService,
    timeline::{
        RoomExt as _, SendTarget, Timeline, TimelineEventItemId, TimelineReadReceiptTracking,
    },
};

use crate::{
    CoreError, Event, ListDiff, PaginationState, Text, TimelineItem, TimelineItemKind, UserError,
    UserRef,
    avatars::Avatars,
    backend::{EventSink, Task},
    convert,
};

/// Events loaded right after opening if the cache has fewer items.
const INITIAL_EVENTS: u16 = 30;

/// State of the open room.
pub(crate) struct OpenRoom {
    pub room_id: OwnedRoomId,
    timeline: Arc<Timeline>,
    room_list: Option<Arc<RoomListService>>,
    paginating: Arc<AtomicBool>,
    events: EventSink,
    _tasks: Vec<Task>,
    _typing_guard: EventHandlerDropGuard,
}

impl Drop for OpenRoom {
    fn drop(&mut self) {
        if let Some(room_list) = &self.room_list {
            room_list.remove_room_subscriptions(&[&self.room_id]);
        }
    }
}

/// Opens `room_id`: builds the timeline, emits the initial
/// [`ListDiff::Reset`] and starts forwarding updates.
pub(crate) async fn open(
    client: &Client,
    room_id: &str,
    room_list: Option<Arc<RoomListService>>,
    avatars: Avatars,
    events: EventSink,
) -> Result<OpenRoom, CoreError> {
    let room_id = RoomId::parse(room_id).map_err(|_| UserError::RoomNotFound)?;
    let room = client.get_room(&room_id).ok_or(UserError::RoomNotFound)?;
    if let Some(room_list) = &room_list {
        // Ask sliding sync for the full state and a longer timeline of this room.
        room_list.set_room_subscriptions(&[&room_id]).await;
    }

    let timeline = Arc::new(
        room.timeline_builder()
            .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
            .build()
            .await?,
    );
    let (items, stream) = timeline.subscribe().await;
    let mut announcer = AvatarAnnouncer::new(avatars, events.clone());
    let initial: Vec<TimelineItem> = items
        .iter()
        .map(|item| convert::timeline_item(item))
        .collect();
    announcer.announce(&initial).await;
    let initial_len = initial.len();
    events.emit(Event::Timeline {
        room_id: room_id.to_string(),
        diffs: vec![ListDiff::Reset(initial)],
    });

    let forward = {
        let events = events.clone();
        let room_id = room_id.to_string();
        Task::spawn(async move {
            let mut stream = pin!(stream);
            while let Some(diffs) = stream.next().await {
                let diffs: Vec<ListDiff<TimelineItem>> = diffs
                    .into_iter()
                    .map(|diff| convert::list_diff(diff, |item| convert::timeline_item(&item)))
                    .collect();
                for diff in &diffs {
                    match diff {
                        ListDiff::Append(items) | ListDiff::Reset(items) => {
                            announcer.announce(items).await;
                        }
                        ListDiff::PushFront(item)
                        | ListDiff::PushBack(item)
                        | ListDiff::Insert { value: item, .. }
                        | ListDiff::Set { value: item, .. } => {
                            announcer.announce(std::slice::from_ref(item)).await;
                        }
                        _ => {}
                    }
                }
                if !events.emit(Event::Timeline {
                    room_id: room_id.clone(),
                    diffs,
                }) {
                    break;
                }
            }
        })
    };

    let (typing_guard, mut typing) = room.subscribe_to_typing_notifications();
    let typing_task = {
        let events = events.clone();
        let room = room.clone();
        Task::spawn(async move {
            while let Ok(user_ids) = typing.recv().await {
                let users = typing_users(&room, user_ids).await;
                if !events.emit(Event::Typing {
                    room_id: room.room_id().to_string(),
                    users,
                }) {
                    break;
                }
            }
        })
    };

    let open = OpenRoom {
        room_id,
        timeline,
        room_list,
        paginating: Arc::new(AtomicBool::new(false)),
        events,
        _tasks: vec![forward, typing_task],
        _typing_guard: typing_guard,
    };
    if initial_len < usize::from(INITIAL_EVENTS) {
        open.paginate_backwards(INITIAL_EVENTS);
    }
    Ok(open)
}

async fn typing_users(room: &Room, user_ids: Vec<OwnedUserId>) -> Vec<UserRef> {
    let mut users = Vec::with_capacity(user_ids.len());
    for user_id in user_ids {
        let member = room.get_member_no_sync(&user_id).await.ok().flatten();
        users.push(UserRef {
            display_name: member
                .as_ref()
                .and_then(|member| member.display_name().map(ToOwned::to_owned)),
            avatar_url: member
                .as_ref()
                .and_then(|member| member.avatar_url().map(ToString::to_string)),
            user_id: user_id.to_string(),
        });
    }
    users
}

impl OpenRoom {
    /// Checks that a command targets this room.
    pub(crate) fn check(&self, room_id: &str) -> Result<(), CoreError> {
        if self.room_id.as_str() == room_id {
            Ok(())
        } else {
            Err(UserError::RoomNotOpen.into())
        }
    }

    /// Loads older events in the background; at most one request at a time.
    pub(crate) fn paginate_backwards(&self, count: u16) {
        if self.paginating.swap(true, Ordering::AcqRel) {
            return;
        }
        let timeline = self.timeline.clone();
        let paginating = self.paginating.clone();
        let events = self.events.clone();
        let errors = self.events.clone();
        let room_id = self.room_id.to_string();
        let emit_state = move |state| {
            events.emit(Event::Pagination {
                room_id: room_id.clone(),
                state,
            })
        };
        emit_state(PaginationState::Loading);
        // Detached on purpose: it ends by itself and holds only the timeline,
        // which is freed when the last task drops it.
        tokio::spawn(async move {
            let result = timeline.paginate_backwards(count).await;
            paginating.store(false, Ordering::Release);
            match result {
                Ok(true) => {
                    emit_state(PaginationState::ReachedStart);
                }
                Ok(false) => {
                    emit_state(PaginationState::Idle);
                }
                Err(error) => {
                    tracing::warn!(%error, "back-pagination failed");
                    emit_state(PaginationState::Idle);
                    errors.emit(Event::Error(UserError::PaginationFailed));
                }
            }
        });
    }

    /// A cloneable handle for background operations on the timeline.
    pub(crate) fn handle(&self) -> RoomHandle {
        RoomHandle {
            timeline: self.timeline.clone(),
        }
    }
}

/// Cloneable access to the open room's timeline for spawned tasks.
pub(crate) struct RoomHandle {
    timeline: Arc<Timeline>,
}

impl RoomHandle {
    /// Queues a Markdown text message; the local echo appears in the timeline.
    pub(crate) async fn send_text(&self, body: &Text) -> Result<(), CoreError> {
        let content = RoomMessageEventContent::text_markdown(body.as_str());
        self.timeline.send(content.into()).await.map_err(|error| {
            tracing::warn!(%error, "could not queue message");
            CoreError::User(UserError::SendFailed)
        })?;
        Ok(())
    }

    /// Retries a failed local echo.
    pub(crate) async fn retry_send(&self, transaction_id: &str) -> Result<(), CoreError> {
        let id = TimelineEventItemId::TransactionId(OwnedTransactionId::from(transaction_id));
        let retried = self
            .timeline
            .retry_send(&id, SendTarget::Event)
            .await
            .map_err(|_| UserError::SendFailed)?;
        if !retried {
            // Recoverable failures disable the room's send queue instead of
            // parking the event; re-enabling it sends everything queued.
            self.timeline.room().send_queue().set_enabled(true);
        }
        Ok(())
    }

    /// Discards a local echo that has not been sent.
    pub(crate) async fn cancel_send(&self, transaction_id: &str) -> Result<(), CoreError> {
        let id = TimelineEventItemId::TransactionId(OwnedTransactionId::from(transaction_id));
        self.timeline
            .abort_send(&id, SendTarget::Event)
            .await
            .map_err(|_| UserError::SendFailed)?;
        Ok(())
    }

    /// Sends a read receipt for the newest event.
    pub(crate) async fn mark_as_read(&self) -> Result<(), CoreError> {
        self.timeline.mark_as_read(ReceiptType::Read).await?;
        Ok(())
    }

    /// Sends a typing notification.
    pub(crate) async fn set_typing(&self, typing: bool) -> Result<(), CoreError> {
        self.timeline.room().typing_notice(typing).await?;
        Ok(())
    }
}

/// Sends [`Event::AvatarLoaded`] once per sender avatar of the open room,
/// right away for cached files, after the download otherwise.
struct AvatarAnnouncer {
    avatars: Avatars,
    events: EventSink,
    seen: HashSet<String>,
}

impl AvatarAnnouncer {
    fn new(avatars: Avatars, events: EventSink) -> Self {
        Self {
            avatars,
            events,
            seen: HashSet::new(),
        }
    }

    async fn announce(&mut self, items: &[TimelineItem]) {
        for item in items {
            let url = match &item.kind {
                TimelineItemKind::Message(message) => message.sender.avatar_url.as_ref(),
                TimelineItemKind::StateChange(change) => change.sender.avatar_url.as_ref(),
                _ => None,
            };
            let Some(url) = url else { continue };
            if !self.seen.insert(url.clone()) {
                continue;
            }
            if let Some(path) = self.avatars.get(url).await {
                self.events.emit(Event::AvatarLoaded {
                    mxc_uri: url.clone(),
                    path,
                });
            }
        }
    }
}

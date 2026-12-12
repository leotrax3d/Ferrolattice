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
    room::edit::EditedContent,
    ruma::{
        OwnedEventId, OwnedRoomId, OwnedTransactionId, OwnedUserId, RoomId,
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::room::message::{RoomMessageEventContent, TextMessageEventContent},
    },
};
use matrix_sdk_ui::{
    RoomListService,
    timeline::{
        AttachmentConfig, MsgLikeKind, RoomExt as _, SendTarget, Timeline, TimelineEventItemId,
        TimelineFocus, TimelineItemContent, TimelineReadReceiptTracking,
        thread_list_service::{ThreadListPaginationState, ThreadListService},
    },
};

use crate::{
    ChatEvent, CoreError, Event, ListDiff, MediaKind, MediaPurpose, PaginationState, Text,
    ThreadEntry, TimelineItem, TimelineItemKind, UserError, UserRef,
    avatars::Avatars,
    backend::{EventSink, Task},
    convert,
    media::{self, MediaStore},
};

/// Events loaded right after opening if the cache has fewer items.
const INITIAL_EVENTS: u16 = 30;

/// State of the open room.
pub(crate) struct OpenRoom {
    pub room_id: OwnedRoomId,
    media: MediaStore,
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

/// Pages `OpenRoom::load_until` loads at most, and events per page.
const LOAD_UNTIL_PAGES: u32 = 60;
const LOAD_UNTIL_PAGE_SIZE: u16 = 50;

/// Marks a chat read without changing which timeline the UI is viewing.
pub(crate) async fn mark_closed_room_read(room: &Room) -> Result<(), CoreError> {
    let timeline = room
        .timeline_builder()
        .with_focus(TimelineFocus::Live {
            hide_threaded_events: true,
        })
        .build()
        .await?;
    mark_timeline_read(&timeline).await
}

async fn mark_timeline_read(timeline: &Timeline) -> Result<(), CoreError> {
    timeline.mark_as_read(ReceiptType::Read).await?;
    // The main-timeline receipt can be thread-scoped. The manual unread flag
    // applies to the whole room and needs its own account data update.
    timeline.room().set_unread_flag(false).await?;
    Ok(())
}

/// Opens `room_id`: builds the timeline, emits the initial
/// [`ListDiff::Reset`] and starts forwarding updates.
#[allow(clippy::too_many_lines)]
pub(crate) async fn open(
    client: &Client,
    room_id: &str,
    room_list: Option<Arc<RoomListService>>,
    avatars: Avatars,
    media: MediaStore,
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
            // Replies live in the thread panel, the root shows a summary.
            .with_focus(TimelineFocus::Live {
                hide_threaded_events: true,
            })
            .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
            .build()
            .await?,
    );
    let (items, stream) = timeline.subscribe().await;
    let mut announcer = AvatarAnnouncer::new(avatars, events.clone());
    let own_id = room.own_user_id().to_owned();
    for item in &items {
        announce_media(&media, item).await;
    }
    let initial: Vec<TimelineItem> = items
        .iter()
        .map(|item| convert::timeline_item(item, &own_id))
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
        let media = media.clone();
        Task::spawn(async move {
            let mut stream = pin!(stream);
            while let Some(diffs) = stream.next().await {
                for diff in &diffs {
                    announce_media_diff(&media, diff).await;
                }
                let diffs: Vec<ListDiff<TimelineItem>> = diffs
                    .into_iter()
                    .map(|diff| {
                        convert::list_diff(diff, |item| convert::timeline_item(&item, &own_id))
                    })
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
        media,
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

    /// Back-paginates until the message `event_id` is part of the timeline
    /// (at most [`LOAD_UNTIL_PAGES`] pages), then reports it with
    /// [`ChatEvent::EventLoaded`]. Waits for a running pagination first.
    pub(crate) fn load_until(&self, event_id: &str) {
        let timeline = self.timeline.clone();
        let paginating = self.paginating.clone();
        let events = self.events.clone();
        let room_id = self.room_id.to_string();
        let event_id = event_id.to_owned();
        tokio::spawn(async move {
            let mut waited = 0;
            while paginating.swap(true, Ordering::AcqRel) {
                waited += 1;
                if waited > 100 {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            events.emit(Event::Pagination {
                room_id: room_id.clone(),
                state: PaginationState::Loading,
            });
            let mut state = PaginationState::Idle;
            let mut found = false;
            for _ in 0..=LOAD_UNTIL_PAGES {
                let items = timeline.items().await;
                found = items.iter().any(|item| {
                    item.as_event()
                        .and_then(|e| e.event_id())
                        .is_some_and(|id| id.as_str() == event_id)
                });
                if found || state == PaginationState::ReachedStart {
                    break;
                }
                match timeline.paginate_backwards(LOAD_UNTIL_PAGE_SIZE).await {
                    Ok(true) => state = PaginationState::ReachedStart,
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, "loading history failed");
                        break;
                    }
                }
            }
            paginating.store(false, Ordering::Release);
            events.emit(Event::Pagination {
                room_id: room_id.clone(),
                state,
            });
            events.emit(Event::Chat(ChatEvent::EventLoaded {
                room_id,
                event_id,
                found,
            }));
        });
    }

    /// Opens the thread that starts at `root_event_id` (replaces any other).
    pub(crate) async fn open_thread(
        &self,
        root_event_id: &str,
        avatars: Avatars,
    ) -> Result<OpenThread, CoreError> {
        let thread_root =
            OwnedEventId::try_from(root_event_id).map_err(|_| UserError::RoomNotFound)?;
        let sdk_room = self.timeline.room().clone();
        let timeline = Arc::new(
            sdk_room
                .timeline_builder()
                .with_focus(TimelineFocus::Thread {
                    thread_id: thread_root.clone(),
                })
                .build()
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "could not open thread");
                    CoreError::User(UserError::ThreadUnavailable)
                })?,
        );
        let (items, stream) = timeline.subscribe().await;
        let own_id = sdk_room.own_user_id().to_owned();
        let mut announcer = AvatarAnnouncer::new(avatars, self.events.clone());
        for item in &items {
            announce_media(&self.media, item).await;
        }
        let initial: Vec<TimelineItem> = items
            .iter()
            .map(|item| convert::timeline_item(item, &own_id))
            .collect();
        announcer.announce(&initial).await;
        let events = self.events.clone();
        let room_name = self.room_id.to_string();
        let root_event = thread_root.to_string();
        events.emit(Event::ThreadTimeline {
            room_id: room_name.clone(),
            root_id: root_event.clone(),
            diffs: vec![ListDiff::Reset(initial)],
        });
        let media = self.media.clone();
        let forward = Task::spawn(async move {
            let mut stream = pin!(stream);
            while let Some(diffs) = stream.next().await {
                for diff in &diffs {
                    announce_media_diff(&media, diff).await;
                }
                let diffs: Vec<ListDiff<TimelineItem>> = diffs
                    .into_iter()
                    .map(|diff| {
                        convert::list_diff(diff, |item| convert::timeline_item(&item, &own_id))
                    })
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
                if !events.emit(Event::ThreadTimeline {
                    room_id: room_name.clone(),
                    root_id: root_event.clone(),
                    diffs,
                }) {
                    break;
                }
            }
        });
        let thread = OpenThread {
            timeline,
            _task: forward,
        };
        thread.paginate();
        Ok(thread)
    }

    /// A cloneable handle for background operations on the timeline.
    pub(crate) fn handle(&self) -> RoomHandle {
        RoomHandle {
            timeline: self.timeline.clone(),
            media: self.media.clone(),
        }
    }
}

/// The open thread: the only extra timeline kept besides the open room's.
pub(crate) struct OpenThread {
    timeline: Arc<Timeline>,
    _task: Task,
}

impl OpenThread {
    /// Loads the thread's older events (the root first); detached, ends by itself.
    fn paginate(&self) {
        let timeline = self.timeline.clone();
        tokio::spawn(async move {
            for _ in 0..4 {
                match timeline.paginate_backwards(30).await {
                    Ok(false) => {}
                    Ok(true) | Err(_) => break,
                }
            }
        });
    }

    /// A cloneable handle for sending into the thread.
    pub(crate) fn handle(&self) -> ThreadHandle {
        ThreadHandle {
            timeline: self.timeline.clone(),
        }
    }
}

/// Cloneable access to the open thread for spawned tasks.
pub(crate) struct ThreadHandle {
    timeline: Arc<Timeline>,
}

impl ThreadHandle {
    /// Queues a Markdown reply in the thread; the local echo appears there.
    pub(crate) async fn send_text(&self, body: &Text) -> Result<(), CoreError> {
        let content = RoomMessageEventContent::from(crate::mentions::text_content(body.as_str()));
        self.timeline.send(content.into()).await.map_err(|error| {
            tracing::warn!(%error, "could not queue thread reply");
            CoreError::User(UserError::SendFailed)
        })?;
        Ok(())
    }

    /// Sends a read receipt for the newest event of the thread.
    pub(crate) async fn mark_as_read(&self) -> Result<(), CoreError> {
        self.timeline.mark_as_read(ReceiptType::Read).await?;
        Ok(())
    }
}

/// Lists the threads of `room` (newest activity first).
pub(crate) async fn thread_list(
    chat: &Room,
    avatars: &Avatars,
) -> Result<Vec<ThreadEntry>, CoreError> {
    use matrix_sdk::ruma::events::receipt::{ReceiptThread, ReceiptType};
    let service = ThreadListService::new(chat.clone());
    for _ in 0..3 {
        service.paginate().await.map_err(|error| {
            tracing::warn!(%error, "thread list failed");
            CoreError::User(UserError::ThreadUnavailable)
        })?;
        if matches!(
            service.pagination_state(),
            ThreadListPaginationState::Idle { end_reached: true }
        ) {
            break;
        }
    }
    let own = chat.own_user_id();
    let mut entries = Vec::new();
    for item in service.items() {
        let Some((root_content, _)) = item
            .root_event
            .content
            .as_ref()
            .and_then(|content| convert::message_content(content, None))
        else {
            continue;
        };
        let root_sender =
            convert::user_ref(&item.root_event.sender, &item.root_event.sender_profile);
        let latest = item.latest_event.as_ref();
        let latest_sender =
            latest.map(|event| convert::user_ref(&event.sender, &event.sender_profile));
        let latest_content = latest
            .and_then(|event| event.content.as_ref())
            .and_then(|content| convert::message_content(content, None))
            .map(|(content, _)| content);
        let unread = match latest {
            Some(latest) if !latest.is_own && item.num_replies > 0 => {
                let seen = chat
                    .load_user_receipt(
                        ReceiptType::Read,
                        &ReceiptThread::Thread(item.root_event.event_id.clone()),
                        own,
                    )
                    .await
                    .ok()
                    .flatten();
                seen.is_none_or(|(event_id, _)| event_id != latest.event_id)
            }
            _ => false,
        };
        for user in [Some(&root_sender), latest_sender.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(url) = &user.avatar_url {
                avatars.get(url).await;
            }
        }
        entries.push(ThreadEntry {
            root_id: item.root_event.event_id.to_string(),
            root_sender,
            root: root_content,
            replies: item.num_replies,
            latest_sender,
            latest: latest_content,
            timestamp_ms: convert::millis(
                latest.map_or(item.root_event.timestamp, |event| event.timestamp),
            ),
            unread,
        });
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.timestamp_ms));
    Ok(entries)
}

/// Cloneable access to the open room's timeline for spawned tasks.
pub(crate) struct RoomHandle {
    timeline: Arc<Timeline>,
    media: MediaStore,
}

impl RoomHandle {
    /// Queues a Markdown text message; the local echo appears in the timeline.
    pub(crate) async fn send_text(&self, body: &Text) -> Result<(), CoreError> {
        let content = RoomMessageEventContent::from(crate::mentions::text_content(body.as_str()));
        self.timeline.send(content.into()).await.map_err(|error| {
            tracing::warn!(%error, "could not queue message");
            CoreError::User(UserError::SendFailed)
        })?;
        Ok(())
    }

    /// Sends a poll with one choice per person.
    pub(crate) async fn create_poll(
        &self,
        question: &Text,
        answers: &[Text],
        disclosed: bool,
    ) -> Result<(), CoreError> {
        use matrix_sdk::ruma::events::{
            AnyMessageLikeEventContent,
            poll::{
                start::PollKind,
                unstable_start::{
                    NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers,
                    UnstablePollStartContentBlock, UnstablePollStartEventContent,
                },
            },
        };
        let question = question.as_str().trim();
        let answers: Vec<UnstablePollAnswer> = answers
            .iter()
            .map(|answer| answer.as_str().trim())
            .filter(|answer| !answer.is_empty())
            .enumerate()
            .map(|(index, answer)| UnstablePollAnswer::new(format!("a{}", index + 1), answer))
            .collect();
        if question.is_empty() || answers.len() < 2 {
            return Err(UserError::SendFailed.into());
        }
        let fallback = std::iter::once(question.to_owned())
            .chain(
                answers
                    .iter()
                    .enumerate()
                    .map(|(index, answer)| format!("{}. {}", index + 1, answer.text)),
            )
            .collect::<Vec<_>>()
            .join("\n");
        let answers = UnstablePollAnswers::try_from(answers)
            .map_err(|_| CoreError::User(UserError::SendFailed))?;
        let mut block = UnstablePollStartContentBlock::new(question, answers);
        block.kind = if disclosed {
            PollKind::Disclosed
        } else {
            PollKind::Undisclosed
        };
        let content =
            AnyMessageLikeEventContent::UnstablePollStart(UnstablePollStartEventContent::New(
                NewUnstablePollStartEventContent::plain_text(fallback, block),
            ));
        self.timeline.send(content).await.map_err(|error| {
            tracing::warn!(%error, "could not queue poll");
            CoreError::User(UserError::SendFailed)
        })?;
        Ok(())
    }

    /// Votes in a poll (see [`crate::Command::VotePoll`]).
    pub(crate) async fn vote_poll(&self, item_id: &str, answer_id: &str) -> Result<(), CoreError> {
        use matrix_sdk::ruma::events::{
            AnyMessageLikeEventContent, poll::unstable_response::UnstablePollResponseEventContent,
        };
        let item = self.find(item_id).await?;
        let event_id = item.event_id().ok_or(UserError::SendFailed)?.to_owned();
        let own = self.timeline.room().own_user_id().to_owned();
        let selected = {
            let poll = item.content().as_poll().ok_or(UserError::SendFailed)?;
            let result = poll.results();
            if result.end_time.is_some()
                || !result.answers.iter().any(|answer| answer.id == answer_id)
            {
                return Err(UserError::SendFailed.into());
            }
            let current: Vec<String> = result
                .answers
                .iter()
                .filter(|answer| {
                    result
                        .votes
                        .get(&answer.id)
                        .is_some_and(|votes| votes.contains(&own))
                })
                .map(|answer| answer.id.clone())
                .collect();
            next_selection(
                &current,
                answer_id,
                usize::try_from(result.max_selections).unwrap_or(1),
            )
        };
        let Some(selected) = selected else {
            return Ok(());
        };
        self.timeline
            .send(AnyMessageLikeEventContent::UnstablePollResponse(
                UnstablePollResponseEventContent::new(selected, event_id),
            ))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "vote failed");
                CoreError::User(UserError::SendFailed)
            })?;
        Ok(())
    }

    /// Ends a poll the user created.
    pub(crate) async fn end_poll(&self, item_id: &str) -> Result<(), CoreError> {
        use matrix_sdk::ruma::events::{
            AnyMessageLikeEventContent, poll::unstable_end::UnstablePollEndEventContent,
        };
        let item = self.find(item_id).await?;
        let event_id = item.event_id().ok_or(UserError::SendFailed)?.to_owned();
        if !item.is_own() {
            return Err(UserError::Forbidden.into());
        }
        let text = item
            .content()
            .as_poll()
            .and_then(matrix_sdk_ui::timeline::PollState::fallback_text)
            .unwrap_or_default();
        self.timeline
            .send(AnyMessageLikeEventContent::UnstablePollEnd(
                UnstablePollEndEventContent::new(text, event_id),
            ))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "ending the poll failed");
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

    // ---- media, reactions, replies (Prompt 5) ----

    /// The event item with the given [`TimelineItem::id`].
    async fn find(
        &self,
        item_id: &str,
    ) -> Result<matrix_sdk_ui::timeline::EventTimelineItem, CoreError> {
        self.timeline
            .items()
            .await
            .iter()
            .find(|item| item.unique_id().0 == item_id)
            .and_then(|item| item.as_event().cloned())
            .ok_or_else(|| CoreError::User(UserError::RoomNotFound))
    }

    /// The event ID of a reply target.
    async fn reply_target(
        &self,
        item_id: Option<&str>,
    ) -> Result<Option<matrix_sdk::ruma::OwnedEventId>, CoreError> {
        let Some(item_id) = item_id else {
            return Ok(None);
        };
        let item = self.find(item_id).await?;
        Ok(Some(
            item.event_id().ok_or(UserError::SendFailed)?.to_owned(),
        ))
    }

    /// Uploads a file as a message with local echo and progress.
    pub(crate) async fn send_media(
        &self,
        path: std::path::PathBuf,
        caption: Option<&Text>,
        reply_to: Option<&str>,
    ) -> Result<(), CoreError> {
        let in_reply_to = self.reply_target(reply_to).await?;
        let prepared = tokio::task::spawn_blocking(move || media::prepare_file(&path))
            .await
            .map_err(|_| UserError::FileUnreadable)??;
        let mut config = prepared.config;
        config.in_reply_to = in_reply_to;
        config.caption = caption
            .filter(|text| !text.as_str().trim().is_empty())
            .map(|text| TextMessageEventContent::markdown(text.as_str()));
        self.send_attachment(prepared.file_name, prepared.data, prepared.mime, config)
            .await
    }

    /// Sends a recorded voice message (Opus in Ogg) with MSC3245 markers.
    pub(crate) async fn send_voice(
        &self,
        ogg: Vec<u8>,
        duration_ms: u64,
        waveform: &[u8],
        reply_to: Option<&str>,
    ) -> Result<(), CoreError> {
        use matrix_sdk::attachment::{AttachmentInfo, BaseAudioInfo};
        let config = AttachmentConfig {
            info: Some(AttachmentInfo::Voice(BaseAudioInfo {
                duration: Some(std::time::Duration::from_millis(duration_ms)),
                size: matrix_sdk::ruma::UInt::try_from(ogg.len() as u64).ok(),
                waveform: Some(waveform.iter().map(|bar| f32::from(*bar) / 255.0).collect()),
            })),
            in_reply_to: self.reply_target(reply_to).await?,
            ..AttachmentConfig::default()
        };
        self.send_attachment(
            "Voice message.ogg".to_owned(),
            ogg,
            "audio/ogg"
                .parse()
                .unwrap_or(mime::APPLICATION_OCTET_STREAM),
            config,
        )
        .await
    }

    async fn send_attachment(
        &self,
        file_name: String,
        data: Vec<u8>,
        mime: mime::Mime,
        config: AttachmentConfig,
    ) -> Result<(), CoreError> {
        self.timeline
            .send_attachment(
                matrix_sdk_ui::timeline::AttachmentSource::Data {
                    bytes: data,
                    filename: file_name,
                },
                mime,
                config,
            )
            .use_send_queue()
            .await
            .map_err(|error| {
                tracing::warn!(%error, "could not queue attachment");
                CoreError::User(UserError::SendFailed)
            })
    }

    /// Adds or removes the user's reaction.
    pub(crate) async fn toggle_reaction(&self, item_id: &str, key: &str) -> Result<(), CoreError> {
        let item = self.find(item_id).await?;
        self.timeline
            .toggle_reaction(&item.identifier(), key)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "reaction failed");
                CoreError::User(UserError::SendFailed)
            })?;
        Ok(())
    }

    /// Sends a Markdown reply.
    pub(crate) async fn send_reply(&self, item_id: &str, body: &Text) -> Result<(), CoreError> {
        let item = self.find(item_id).await?;
        let event_id = item.event_id().ok_or(UserError::SendFailed)?.to_owned();
        let content = crate::mentions::text_content(body.as_str());
        self.timeline
            .send_reply(content, event_id)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "reply failed");
                CoreError::User(UserError::SendFailed)
            })?;
        Ok(())
    }

    /// Replaces the text or caption of an own message.
    pub(crate) async fn edit(&self, item_id: &str, body: &Text) -> Result<(), CoreError> {
        let item = self.find(item_id).await?;
        if !item.is_editable() {
            return Err(UserError::Forbidden.into());
        }
        let new_content = if media::from_content(item.content()).is_some() {
            EditedContent::MediaCaption {
                caption: Some(body.as_str().to_owned()),
                formatted_caption: None,
                mentions: None,
            }
        } else {
            EditedContent::RoomMessage(crate::mentions::text_content(body.as_str()))
        };
        self.timeline
            .edit(&item.identifier(), new_content)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "edit failed");
                CoreError::User(UserError::SendFailed)
            })
    }

    /// Deletes a message.
    pub(crate) async fn redact(&self, item_id: &str) -> Result<(), CoreError> {
        let item = self.find(item_id).await?;
        self.timeline
            .redact(&item.identifier(), None)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "redaction failed");
                CoreError::User(UserError::Forbidden)
            })
    }

    /// Sends a copy of a message to another room.
    pub(crate) async fn forward(&self, item_id: &str, target: &str) -> Result<(), CoreError> {
        let item = self.find(item_id).await?;
        let TimelineItemContent::MsgLike(msg_like) = item.content() else {
            return Err(UserError::SendFailed.into());
        };
        let MsgLikeKind::Message(message) = &msg_like.kind else {
            return Err(UserError::SendFailed.into());
        };
        let content = RoomMessageEventContent::new(message.msgtype().clone());
        let target = RoomId::parse(target).map_err(|_| UserError::RoomNotFound)?;
        let room = self
            .timeline
            .room()
            .client()
            .get_room(&target)
            .ok_or(UserError::RoomNotFound)?;
        room.send_queue()
            .send(content.into())
            .await
            .map_err(|error| {
                tracing::warn!(%error, "forwarding failed");
                CoreError::User(UserError::SendFailed)
            })?;
        Ok(())
    }

    /// Makes the file of a media message available locally.
    pub(crate) async fn fetch_media(
        &self,
        item_id: &str,
        purpose: &MediaPurpose,
    ) -> Result<std::path::PathBuf, CoreError> {
        let item = self.find(item_id).await?;
        let request = media::from_content(item.content()).ok_or(UserError::MediaFailed)?;
        let view = matches!(purpose, MediaPurpose::View)
            && matches!(request.info.kind, MediaKind::Image | MediaKind::Sticker);
        let path = self.media.fetch(&request, view).await?;
        match purpose {
            MediaPurpose::SaveTo(destination) => {
                tokio::fs::copy(&path, destination).await?;
                Ok(destination.clone())
            }
            _ => Ok(path),
        }
    }

    /// Fetches a voice message and decodes it to mono PCM at 48 kHz.
    pub(crate) async fn load_voice(&self, item_id: &str) -> Result<Vec<f32>, CoreError> {
        let item = self.find(item_id).await?;
        let request = media::from_content(item.content()).ok_or(UserError::MediaFailed)?;
        let path = self.media.fetch(&request, false).await?;
        let bytes = tokio::fs::read(&path).await?;
        tokio::task::spawn_blocking(move || crate::voice::decode_ogg(&bytes))
            .await
            .map_err(|_| UserError::MediaFailed)?
    }

    /// Sends a read receipt for the newest event.
    pub(crate) async fn mark_as_read(&self) -> Result<(), CoreError> {
        mark_timeline_read(&self.timeline).await
    }

    /// Sends a typing notification.
    pub(crate) async fn set_typing(&self, typing: bool) -> Result<(), CoreError> {
        self.timeline.room().typing_notice(typing).await?;
        Ok(())
    }
}

/// Starts the thumbnail of a media message, if the item is one.
async fn announce_media(media: &MediaStore, item: &matrix_sdk_ui::timeline::TimelineItem) {
    if let Some(event) = item.as_event()
        && let Some(request) = media::from_content(event.content())
    {
        media.announce_thumbnail(&request).await;
    }
}

async fn announce_media_diff(
    media: &MediaStore,
    diff: &matrix_sdk_ui::eyeball_im::VectorDiff<Arc<matrix_sdk_ui::timeline::TimelineItem>>,
) {
    use matrix_sdk_ui::eyeball_im::VectorDiff;
    match diff {
        VectorDiff::Append { values } | VectorDiff::Reset { values } => {
            for item in values {
                announce_media(media, item).await;
            }
        }
        VectorDiff::PushFront { value }
        | VectorDiff::PushBack { value }
        | VectorDiff::Insert { value, .. }
        | VectorDiff::Set { value, .. } => announce_media(media, value).await,
        _ => {}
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

/// The answers to send after the user clicked `clicked`; `None` if nothing
/// changes. One-choice polls replace the vote, others toggle it.
pub(crate) fn next_selection(
    current: &[String],
    clicked: &str,
    max_selections: usize,
) -> Option<Vec<String>> {
    if max_selections <= 1 {
        return (current != [clicked.to_owned()]).then(|| vec![clicked.to_owned()]);
    }
    let mut selected = current.to_vec();
    if let Some(position) = selected.iter().position(|answer| answer == clicked) {
        selected.remove(position);
    } else {
        if selected.len() >= max_selections {
            selected.remove(0);
        }
        selected.push(clicked.to_owned());
    }
    Some(selected)
}

#[cfg(test)]
mod tests {
    use super::next_selection;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn one_choice_polls_replace_the_vote() {
        assert_eq!(next_selection(&[], "a1", 1), Some(list(&["a1"])));
        assert_eq!(next_selection(&list(&["a1"]), "a2", 1), Some(list(&["a2"])));
        assert_eq!(next_selection(&list(&["a1"]), "a1", 1), None);
    }

    #[test]
    fn multiple_choice_polls_toggle_and_respect_the_limit() {
        assert_eq!(
            next_selection(&list(&["a1"]), "a2", 2),
            Some(list(&["a1", "a2"]))
        );
        assert_eq!(
            next_selection(&list(&["a1", "a2"]), "a3", 2),
            Some(list(&["a2", "a3"]))
        );
        assert_eq!(
            next_selection(&list(&["a1", "a2"]), "a1", 2),
            Some(list(&["a2"]))
        );
    }
}

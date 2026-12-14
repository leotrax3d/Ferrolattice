//! The backend thread: its own tokio runtime, fed by a command channel and
//! reporting through an event channel.

use std::{
    future::Future,
    pin::pin,
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

use futures_util::StreamExt as _;
use matrix_sdk::{
    Client, SessionChange,
    config::SyncSettings,
    ruma::{
        RoomId,
        api::client::{filter::FilterDefinition, sync::sync_events::v3::Filter},
    },
    sliding_sync::Version as SlidingSyncVersion,
};
use matrix_sdk_ui::sync_service::{self, SyncService};
use tokio::{sync::mpsc, task::JoinHandle as TaskHandle};

use crate::{
    BackendConfig, ChatCommand, Command, CoreError, Event, SessionInfo, SessionState, SyncMode,
    SyncState, UserError, VoiceState,
    avatars::Avatars,
    media::MediaStore,
    room::{self, OpenRoom},
    room_list,
    session::{self, SessionMeta},
    voice_session::VoiceSession,
};

const THREAD_NAME: &str = "ferrolattice-backend";
/// Upper bound for network calls the main loop waits for (logout).
const NETWORK_TIMEOUT: Duration = Duration::from_secs(15);
/// Long-poll timeout of classic sync.
const CLASSIC_SYNC_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait between sync retries while offline.
const MAX_RETRY_DELAY: Duration = Duration::from_mins(1);

/// Receiving end of the backend's event channel.
///
/// The channel is unbounded so the backend never waits on a slow UI. Call
/// [`mpsc::UnboundedReceiver::blocking_recv`] from a plain thread or `recv().await`
/// from async code. It yields `None` once the backend has stopped.
pub type EventReceiver = mpsc::UnboundedReceiver<Event>;

/// Handle to a running backend, used to send [`Command`]s.
///
/// Dropping the handle shuts the backend down and waits for its thread.
#[derive(Debug)]
pub struct BackendHandle {
    commands: mpsc::UnboundedSender<Command>,
    thread: Option<JoinHandle<()>>,
}

/// Starts the backend with the platform directories and the OS keyring.
///
/// Returns the handle for sending commands and the receiver for the events the
/// backend emits. The first event is always [`Event::Ready`], followed by an
/// [`Event::Session`]; the last one is [`Event::Stopped`].
///
/// # Errors
///
/// Fails if there is no data directory, or if the runtime cannot be built or
/// the thread cannot be spawned.
#[cfg(not(feature = "mock"))]
pub fn spawn() -> Result<(BackendHandle, EventReceiver), CoreError> {
    spawn_with(BackendConfig::platform_default()?)
}

/// Starts the mock backend (feature `mock`): same commands and events, but
/// generated fake data and no network, keyring or disk access.
///
/// # Errors
///
/// Fails if the thread cannot be spawned.
#[cfg(feature = "mock")]
pub fn spawn() -> Result<(BackendHandle, EventReceiver), CoreError> {
    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let thread = thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || crate::mock::run(command_rx, &event_tx))
        .map_err(CoreError::ThreadSpawn)?;
    Ok((
        BackendHandle {
            commands: command_tx,
            thread: Some(thread),
        },
        event_rx,
    ))
}

/// Starts the backend with an explicit configuration (tests, portable mode).
///
/// # Errors
///
/// Fails if the runtime cannot be built or the thread cannot be spawned.
pub fn spawn_with(config: BackendConfig) -> Result<(BackendHandle, EventReceiver), CoreError> {
    // A current-thread runtime keeps the thread count and memory low; the
    // backend is I/O bound. Keyring calls go to the blocking pool.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_name(THREAD_NAME)
        .max_blocking_threads(4)
        .build()
        .map_err(CoreError::Runtime)?;

    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();

    let thread = thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || runtime.block_on(run(config, command_rx, EventSink(event_tx))))
        .map_err(CoreError::ThreadSpawn)?;

    let handle = BackendHandle {
        commands: command_tx,
        thread: Some(thread),
    };
    Ok((handle, event_rx))
}

impl BackendHandle {
    /// Queues a command for the backend. Never blocks.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::BackendStopped`] if the backend is no longer running.
    pub fn send(&self, command: Command) -> Result<(), CoreError> {
        self.commands
            .send(command)
            .map_err(|_| CoreError::BackendStopped)
    }

    /// Asks the backend to stop and waits until its thread has finished.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::BackendPanicked`] if the backend thread panicked.
    pub fn shutdown(mut self) -> Result<(), CoreError> {
        self.stop_and_join()
    }

    fn stop_and_join(&mut self) -> Result<(), CoreError> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        // If the backend already stopped on its own, the send fails; joining
        // is still correct.
        let _ = self.commands.send(Command::Shutdown);
        thread.join().map_err(|_| CoreError::BackendPanicked)
    }
}

impl Drop for BackendHandle {
    fn drop(&mut self) {
        if let Err(error) = self.stop_and_join() {
            tracing::error!(%error, "backend did not stop cleanly");
        }
    }
}

/// Cloneable sender for events to the UI.
#[derive(Debug, Clone)]
pub(crate) struct EventSink(mpsc::UnboundedSender<Event>);

impl EventSink {
    /// Sends an event; `false` once the UI has dropped the receiver.
    pub(crate) fn emit(&self, event: Event) -> bool {
        self.0.send(event).is_ok()
    }

    pub(crate) fn error(&self, error: &CoreError) {
        let user_error = error.user_error();
        // `Display` of `CoreError` never contains secrets or message texts.
        tracing::warn!(%error, ?user_error, "operation failed");
        self.emit(Event::Error(user_error));
    }
}

/// A spawned task that is aborted when dropped.
#[derive(Debug)]
pub(crate) struct Task(TaskHandle<()>);

impl Task {
    #[cfg(feature = "calls")]
    pub(crate) fn is_running(&self) -> bool {
        !self.0.is_finished()
    }

    pub(crate) fn spawn(future: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(future))
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Results of background work, handled on the main loop.
enum Internal {
    LoggedIn {
        client: Client,
        meta: SessionMeta,
    },
    LoginFailed {
        store_id: Option<String>,
        error: CoreError,
        /// Remove the stored session (restore found it unusable).
        wipe_session: bool,
    },
    SessionExpired,
}

/// How the session syncs.
enum SyncHandle {
    Sliding(Arc<SyncService>),
    Classic,
}

/// A logged-in session.
struct Session {
    client: Client,
    meta: SessionMeta,
    avatars: Avatars,
    media: MediaStore,
    voice: VoiceSession,
    #[cfg(feature = "calls")]
    calls: crate::calls::Calls,
    sync: SyncHandle,
    room: Option<OpenRoom>,
    /// The open thread of the open room.
    thread: Option<crate::room::OpenThread>,
    profile_task: Option<Task>,
    crypto: crate::crypto::Crypto,
    chat: crate::chat::Chat,
    /// The running "link a new device" flow.
    qr_link: Option<Task>,
    tasks: Vec<Task>,
}

impl Session {
    fn room_list_service(&self) -> Option<Arc<matrix_sdk_ui::RoomListService>> {
        match &self.sync {
            SyncHandle::Sliding(service) => Some(service.room_list_service()),
            SyncHandle::Classic => None,
        }
    }

    /// Stops syncing and closes the room; the client stays usable.
    async fn stop(&mut self) {
        #[cfg(feature = "calls")]
        {
            self.calls = crate::calls::Calls::default();
        }
        self.thread = None;
        self.room = None;
        self.profile_task = None;
        self.voice.stop_all();
        if let SyncHandle::Sliding(service) = &self.sync {
            service.stop().await;
        }
        self.tasks.clear();
    }
}

struct Backend {
    config: BackendConfig,
    events: EventSink,
    internal: mpsc::UnboundedSender<Internal>,
    login: Option<Task>,
    /// Answers of the running QR flow (sign-in or device linking).
    qr: crate::qr::Controls,
    session: Option<Session>,
}

/// The backend's main loop.
async fn run(
    config: BackendConfig,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: EventSink,
) {
    tracing::debug!("backend started");
    let (internal_tx, mut internal_rx) = mpsc::unbounded_channel();
    let mut backend = Backend {
        config,
        events,
        internal: internal_tx,
        login: None,
        qr: crate::qr::Controls::default(),
        session: None,
    };

    if let Err(error) = backend.config.prepare_dirs().await {
        tracing::warn!(%error, "could not create private data directories");
    }
    if backend.events.emit(Event::Ready) {
        backend.start_restore().await;
        loop {
            tokio::select! {
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    if !backend.handle(command).await {
                        break;
                    }
                }
                Some(internal) = internal_rx.recv() => backend.handle_internal(internal).await,
            }
        }
    }

    backend.login = None;
    if let Some(mut session) = backend.session.take() {
        session.stop().await;
    }
    // Close the command channel before announcing the stop, so that any
    // `send` after `Event::Stopped` reliably fails.
    drop(commands);
    // The receiver may already be gone; nobody is left to tell in that case.
    let _ = backend.events.emit(Event::Stopped);
    tracing::debug!("backend stopped");
}

impl Backend {
    /// Restores a stored session, if any.
    async fn start_restore(&mut self) {
        let meta = match session::load_meta(&self.config).await {
            Ok(meta) => meta,
            Err(error) => {
                self.events.error(&error);
                if let Err(error) = session::wipe(&self.config, None).await {
                    tracing::warn!(%error, "could not remove unreadable session file");
                }
                None
            }
        };
        session::remove_orphaned_stores(&self.config, meta.as_ref().map(|m| m.store_id.as_str()))
            .await;
        let Some(meta) = meta else {
            self.events.emit(Event::Session(SessionState::LoggedOut));
            return;
        };

        self.events.emit(Event::Session(SessionState::Restoring));
        let config = self.config.clone();
        let internal = self.internal.clone();
        self.login = Some(Task::spawn(async move {
            let message = match session::restore(&config, &meta).await {
                Ok(client) => Internal::LoggedIn { client, meta },
                Err(error) => {
                    // A locked keyring may work next time; keep the session then.
                    let wipe_session = error.user_error() != UserError::KeyringUnavailable;
                    Internal::LoginFailed {
                        store_id: wipe_session.then(|| meta.store_id.clone()),
                        error,
                        wipe_session,
                    }
                }
            };
            let _ = internal.send(message);
        }));
    }

    /// Handles one command; `false` stops the backend.
    async fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Ping(token) => return self.events.emit(Event::Pong(token)),
            Command::Shutdown => return false,
            Command::CheckHomeserver { server } => {
                let events = self.events.clone();
                tokio::spawn(async move {
                    match session::check_homeserver(&server).await {
                        Ok(info) => {
                            events.emit(Event::HomeserverChecked(info));
                        }
                        Err(error) => {
                            let user_error = error.user_error();
                            tracing::warn!(%error, ?user_error, "homeserver check failed");
                            events.emit(Event::HomeserverCheckFailed {
                                server,
                                error: user_error,
                            });
                        }
                    }
                });
            }
            Command::LoginPassword {
                server,
                username,
                password,
            } => self.start_login(server, LoginKind::Password { username, password }),
            Command::LoginBrowser {
                server,
                identity_provider,
            } => self.start_login(server, LoginKind::Browser { identity_provider }),
            Command::RegisterBrowser { server } => self.start_login(server, LoginKind::Register),
            Command::LoginQr { server } => self.start_login(server, LoginKind::Qr),
            Command::Qr(command) => self.handle_qr(command),
            Command::CancelLogin => {
                if self.login.take().is_some() && self.session.is_none() {
                    self.events.emit(Event::Session(SessionState::LoggedOut));
                }
            }
            Command::Logout => self.logout(true).await,
            Command::RemoveSession => self.logout(false).await,
            other => {
                if let Err(error) = self.handle_session_command(other).await {
                    self.events.error(&error);
                }
            }
        }
        true
    }

    /// Commands that need a logged-in session.
    #[allow(clippy::too_many_lines)]
    async fn handle_session_command(&mut self, command: Command) -> Result<(), CoreError> {
        let session = self.session.as_mut().ok_or(UserError::NotLoggedIn)?;
        match command {
            Command::AcceptInvite { room_id } | Command::DeclineInvite { room_id }
                if RoomId::parse(&room_id).is_err() =>
            {
                return Err(UserError::RoomNotFound.into());
            }
            Command::AcceptInvite { room_id } => {
                let room = get_room(&session.client, &room_id)?;
                spawn_reporting(self.events.clone(), async move {
                    room.join().await.map_err(|error| {
                        tracing::warn!(%error, "joining failed");
                        CoreError::User(UserError::InviteFailed)
                    })
                });
            }
            Command::DeclineInvite { room_id } => {
                let room = get_room(&session.client, &room_id)?;
                spawn_reporting(self.events.clone(), async move {
                    room.leave().await.map_err(|error| {
                        tracing::warn!(%error, "rejecting invite failed");
                        CoreError::User(UserError::InviteFailed)
                    })
                });
            }
            Command::LeaveRoom { room_id } => {
                let room = get_room(&session.client, &room_id)?;
                if session.room.as_ref().is_some_and(|r| r.room_id == room_id) {
                    session.room = None;
                }
                spawn_reporting(self.events.clone(), async move {
                    room.leave().await.map_err(|error| {
                        tracing::warn!(%error, "leaving the room failed");
                        CoreError::User(UserError::LeaveFailed)
                    })
                });
            }
            #[cfg(feature = "calls")]
            Command::DeclineCall { room_id, event_id } => {
                let room = get_room(&session.client, &room_id)?;
                if let Ok(id) = matrix_sdk::ruma::EventId::parse(event_id) {
                    let events = self.events.clone();
                    tokio::spawn(async move {
                        let content =
                            matrix_sdk::ruma::events::rtc::decline::RtcDeclineEventContent::new(id);
                        if let Err(error) = room.send(content).await {
                            events.error(&CoreError::from(error));
                        }
                    });
                }
            }
            #[cfg(feature = "calls")]
            Command::StartCall { room_id, video } => {
                if let Ok(room) = get_room(&session.client, &room_id)
                    && open_room(session, &room_id).is_ok()
                    && room.state() == matrix_sdk::RoomState::Joined
                {
                    session.calls.start(room, video, self.events.clone());
                } else {
                    self.events.emit(Event::CallEnded { failed: true });
                }
            }
            #[cfg(feature = "calls")]
            Command::EndCall => session.calls.end(&self.events),
            Command::OpenRoom { room_id } => {
                #[cfg(feature = "calls")]
                session.calls.watch(
                    get_room(&session.client, &room_id).ok(),
                    self.events.clone(),
                );
                // Drop the old timelines first so two rooms are never in memory.
                session.thread = None;
                session.room = None;
                session.room = Some(
                    room::open(
                        &session.client,
                        &room_id,
                        session.room_list_service(),
                        session.avatars.clone(),
                        session.media.clone(),
                        self.events.clone(),
                    )
                    .await?,
                );
                if let Some(room) = &session.room {
                    session.crypto.room_opened(&room.room_id);
                }
            }
            Command::CloseRoom => {
                #[cfg(feature = "calls")]
                session.calls.watch(None, self.events.clone());
                session.thread = None;
                session.room = None;
            }
            Command::PaginateBackwards { room_id, count } => {
                let room = open_room(session, &room_id)?;
                room.paginate_backwards(count);
            }
            Command::QuickReply { room_id, body } => {
                let room = get_room(&session.client, &room_id)?;
                spawn_reporting(self.events.clone(), async move {
                    crate::notifications::quick_reply(&room, &body).await
                });
            }
            Command::SetMuted { room_id, muted } => {
                let room = get_room(&session.client, &room_id)?;
                spawn_reporting(self.events.clone(), async move {
                    crate::notifications::set_muted(&room, muted).await
                });
            }
            Command::SendText { room_id, body } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(
                    self.events.clone(),
                    async move { room.send_text(&body).await },
                );
            }
            Command::RetrySend {
                room_id,
                transaction_id,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(self.events.clone(), async move {
                    room.retry_send(&transaction_id).await
                });
            }
            Command::CancelSend {
                room_id,
                transaction_id,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(self.events.clone(), async move {
                    room.cancel_send(&transaction_id).await
                });
            }
            Command::MarkAsRead { room_id } => {
                if let Ok(room) = open_room(session, &room_id) {
                    let room = room.handle();
                    spawn_reporting(
                        self.events.clone(),
                        async move { room.mark_as_read().await },
                    );
                } else {
                    let room = get_room(&session.client, &room_id)?;
                    spawn_reporting(self.events.clone(), async move {
                        crate::room::mark_closed_room_read(&room).await
                    });
                }
            }
            Command::SetUnread { room_id, unread } => {
                let room = get_room(&session.client, &room_id)?;
                spawn_reporting(self.events.clone(), async move {
                    Ok(room.set_unread_flag(unread).await?)
                });
            }
            Command::SetPinned { room_id, pinned } => {
                let room = get_room(&session.client, &room_id)?;
                spawn_reporting(self.events.clone(), async move {
                    room_list::set_tag(
                        &room,
                        matrix_sdk::ruma::events::tag::TagName::Favorite,
                        pinned,
                    )
                    .await
                });
            }
            Command::SetArchived { room_id, archived } => {
                let room = get_room(&session.client, &room_id)?;
                spawn_reporting(self.events.clone(), async move {
                    room_list::set_tag(&room, room_list::archive_tag(), archived).await
                });
            }
            Command::SetTyping { room_id, typing } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(
                    self.events.clone(),
                    async move { room.set_typing(typing).await },
                );
            }
            Command::BrowseSpace { space_id } => {
                let client = session.client.clone();
                let avatars = session.avatars.clone();
                let events = self.events.clone();
                spawn_reporting(self.events.clone(), async move {
                    crate::spaces::browse(&client, &space_id, &avatars, &events).await
                });
            }
            Command::JoinSpaceRoom { room_id, via } => {
                let client = session.client.clone();
                let events = self.events.clone();
                spawn_reporting(self.events.clone(), async move {
                    crate::spaces::join(&client, &room_id, &via).await?;
                    events.emit(Event::SpaceRoomJoined { room_id });
                    Ok(())
                });
            }
            Command::OpenThread {
                room_id,
                root_event_id,
            } => {
                session.thread = None;
                let room = open_room(session, &room_id)?;
                let thread = room
                    .open_thread(&root_event_id, session.avatars.clone())
                    .await?;
                session.thread = Some(thread);
            }
            Command::CloseThread => session.thread = None,
            Command::SendThreadText { room_id, body } => {
                open_room(session, &room_id)?;
                let thread = session
                    .thread
                    .as_ref()
                    .ok_or(UserError::RoomNotOpen)?
                    .handle();
                spawn_reporting(
                    self.events.clone(),
                    async move { thread.send_text(&body).await },
                );
            }
            Command::MarkThreadAsRead { room_id } => {
                open_room(session, &room_id)?;
                let thread = session
                    .thread
                    .as_ref()
                    .ok_or(UserError::RoomNotOpen)?
                    .handle();
                spawn_reporting(
                    self.events.clone(),
                    async move { thread.mark_as_read().await },
                );
            }
            Command::LoadThreads { room_id } => {
                let room = get_room(&session.client, &room_id)?;
                let avatars = session.avatars.clone();
                let events = self.events.clone();
                spawn_reporting(self.events.clone(), async move {
                    let threads = crate::room::thread_list(&room, &avatars).await?;
                    events.emit(Event::ThreadList { room_id, threads });
                    Ok(())
                });
            }
            Command::Profile(action) => {
                session.profile_task = Some(Task::spawn(crate::profile::run(
                    session.client.clone(),
                    session.avatars.clone(),
                    self.events.clone(),
                    action,
                )));
            }
            Command::Crypto(command) => session.crypto.handle(command),
            Command::Chat(command @ ChatCommand::SaveDraft { .. }) => {
                // Commit each local change in command order, even right before shutdown.
                session.chat.run(command).await?;
            }
            Command::Chat(ChatCommand::LoadUntil { room_id, event_id }) => {
                open_room(session, &room_id)?.load_until(&event_id);
            }
            Command::Chat(command) => session.chat.handle(command),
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
            | Command::CreatePoll { .. }
            | Command::VotePoll { .. }
            | Command::EndPoll { .. }
            | Command::Redact { .. }
            | Command::Forward { .. }) => self.handle_media_command(other)?,
            // Handled in `handle`.
            Command::Ping(_)
            | Command::Shutdown
            | Command::CheckHomeserver { .. }
            | Command::LoginPassword { .. }
            | Command::LoginBrowser { .. }
            | Command::RegisterBrowser { .. }
            | Command::LoginQr { .. }
            | Command::Qr(_)
            | Command::CancelLogin
            | Command::Logout
            | Command::RemoveSession => {}
        }
        Ok(())
    }

    /// Media, reaction, reply and voice commands (Prompt 5).
    #[allow(clippy::too_many_lines)]
    fn handle_media_command(&mut self, command: Command) -> Result<(), CoreError> {
        let session = self.session.as_ref().ok_or(UserError::NotLoggedIn)?;
        let events = self.events.clone();
        match command {
            Command::SendMedia {
                room_id,
                path,
                caption,
                reply_to,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(events, async move {
                    room.send_media(path, caption.as_ref(), reply_to.as_deref())
                        .await
                });
            }
            Command::StartVoiceRecording => {
                let voice = session.voice.clone();
                spawn_reporting(events.clone(), async move {
                    voice.start_recording(events).await
                });
            }
            Command::StopVoiceRecording {
                send,
                room_id,
                reply_to,
            } => {
                let room = if send {
                    Some((open_room(session, &room_id)?.handle(), reply_to))
                } else {
                    None
                };
                let voice = session.voice.clone();
                spawn_reporting(events, async move { voice.stop_recording(room).await });
            }
            Command::FetchMedia {
                room_id,
                item_id,
                purpose,
            } => {
                let room = open_room(session, &room_id)?.handle();
                tokio::spawn(async move {
                    let path = match room.fetch_media(&item_id, &purpose).await {
                        Ok(path) => Some(path),
                        Err(error) => {
                            events.error(&error);
                            None
                        }
                    };
                    events.emit(Event::MediaFetched {
                        item_id,
                        purpose,
                        path,
                    });
                });
            }
            Command::PlayVoice {
                room_id,
                item_id,
                speed,
            } => {
                let room = open_room(session, &room_id)?.handle();
                let voice = session.voice.clone();
                spawn_reporting(events.clone(), async move {
                    let result = voice
                        .play(room, item_id.clone(), speed.factor(), events.clone())
                        .await;
                    if result.is_err() {
                        events.emit(Event::VoicePlayback {
                            item_id,
                            state: VoiceState::Finished,
                            position_ms: 0,
                        });
                    }
                    result
                });
            }
            Command::PauseVoice => session.voice.pause(&events),
            Command::SetVoiceSpeed { speed } => {
                let voice = session.voice.clone();
                spawn_reporting(events.clone(), async move {
                    voice.set_speed(speed.factor(), events).await
                });
            }
            Command::ToggleReaction {
                room_id,
                item_id,
                key,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(
                    events,
                    async move { room.toggle_reaction(&item_id, &key).await },
                );
            }
            Command::SendReply {
                room_id,
                item_id,
                body,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(
                    events,
                    async move { room.send_reply(&item_id, &body).await },
                );
            }
            Command::EditMessage {
                room_id,
                item_id,
                body,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(events, async move { room.edit(&item_id, &body).await });
            }
            Command::CreatePoll {
                room_id,
                question,
                answers,
                disclosed,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(events, async move {
                    room.create_poll(&question, &answers, disclosed).await
                });
            }
            Command::VotePoll {
                room_id,
                item_id,
                answer_id,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(
                    events,
                    async move { room.vote_poll(&item_id, &answer_id).await },
                );
            }
            Command::EndPoll { room_id, item_id } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(events, async move { room.end_poll(&item_id).await });
            }
            Command::Redact { room_id, item_id } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(events, async move { room.redact(&item_id).await });
            }
            Command::Forward {
                room_id,
                item_id,
                target_room_id,
            } => {
                let room = open_room(session, &room_id)?.handle();
                spawn_reporting(events, async move {
                    room.forward(&item_id, &target_room_id).await
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_qr(&mut self, command: crate::QrCommand) {
        use crate::QrCommand;
        match command {
            QrCommand::LinkDevice => {
                let Some(session) = self.session.as_mut() else {
                    self.events.emit(Event::Error(UserError::NotLoggedIn));
                    return;
                };
                let (client, events, controls) =
                    (session.client.clone(), self.events.clone(), self.qr.clone());
                session.qr_link = Some(Task::spawn(async move {
                    if let Err(error) =
                        crate::qr::link_device(client, events.clone(), controls).await
                    {
                        events.emit(Event::Qr(crate::QrEvent {
                            flow: crate::QrFlow::LinkDevice,
                            step: crate::QrStep::Failed(error.user_error()),
                        }));
                    }
                }));
            }
            QrCommand::SubmitCheckCode { code } => self.qr.submit_check_code(code),
            QrCommand::ConfirmApproval => self.qr.confirm_approval(),
            QrCommand::Cancel => {
                if let Some(session) = self.session.as_mut() {
                    session.qr_link = None;
                } else if self.login.take().is_some() {
                    self.events.emit(Event::Session(SessionState::LoggedOut));
                }
                self.qr.clear();
            }
        }
    }

    fn start_login(&mut self, server: String, kind: LoginKind) {
        if self.session.is_some() || self.login.is_some() {
            self.events.emit(Event::Error(UserError::AlreadyLoggedIn));
            return;
        }
        self.events.emit(Event::Session(SessionState::LoggingIn));
        let config = self.config.clone();
        let events = self.events.clone();
        let internal = self.internal.clone();
        let controls = self.qr.clone();
        self.login = Some(Task::spawn(async move {
            let message = match session::create_store(&config).await {
                Err(error) => Internal::LoginFailed {
                    store_id: None,
                    error,
                    wipe_session: false,
                },
                Ok(store) => {
                    let result = async {
                        let client = session::build_client(&config, &server, &store).await?;
                        match &kind {
                            LoginKind::Password { username, password } => {
                                session::login_password(
                                    &client,
                                    &config,
                                    username,
                                    password.expose(),
                                )
                                .await?;
                            }
                            LoginKind::Register => {
                                session::register_browser(&client, &events).await?;
                            }
                            LoginKind::Qr => {
                                crate::qr::sign_in(&client, &events, &controls).await?;
                                // The server may differ from the one typed in.
                                session::select_sync_version(&client).await;
                            }
                            LoginKind::Browser { identity_provider } => {
                                session::login_browser(
                                    &client,
                                    &config,
                                    identity_provider.as_deref(),
                                    &events,
                                )
                                .await?;
                            }
                        }
                        let meta =
                            session::persist_session(&config, &client, &store.store_id).await?;
                        Ok::<_, CoreError>((client, meta))
                    }
                    .await;
                    match result {
                        Ok((client, meta)) => Internal::LoggedIn { client, meta },
                        Err(error) => Internal::LoginFailed {
                            store_id: Some(store.store_id),
                            error,
                            wipe_session: false,
                        },
                    }
                }
            };
            let _ = internal.send(message);
        }));
    }

    async fn handle_internal(&mut self, message: Internal) {
        match message {
            Internal::LoggedIn { client, meta } => {
                self.login = None;
                self.start_session(client, meta).await;
            }
            Internal::LoginFailed {
                store_id,
                error,
                wipe_session,
            } => {
                self.login = None;
                self.events.error(&error);
                let result = if wipe_session {
                    session::wipe(&self.config, store_id.as_deref()).await
                } else if let Some(store_id) = &store_id {
                    // A failed new login: drop only its fresh store.
                    self.config
                        .secrets
                        .delete(store_id)
                        .await
                        .and(session::remove_dir(&self.config.store_dir(store_id)).await)
                } else {
                    Ok(())
                };
                if let Err(error) = result {
                    tracing::warn!(%error, "cleanup after failed login failed");
                }
                self.events.emit(Event::Session(SessionState::LoggedOut));
            }
            Internal::SessionExpired => {
                if self.session.is_some() {
                    self.events.emit(Event::Error(UserError::SessionExpired));
                    self.logout(false).await;
                }
            }
        }
    }

    async fn start_session(&mut self, client: Client, meta: SessionMeta) {
        let info = SessionInfo {
            user_id: meta.user_id.clone(),
            device_id: client
                .device_id()
                .map(ToString::to_string)
                .unwrap_or_default(),
            homeserver: meta.homeserver.clone(),
        };
        self.events
            .emit(Event::Session(SessionState::LoggedIn(info)));
        self.events.emit(Event::Sync(SyncState::Starting));

        let avatars = Avatars::new(
            self.config.avatar_dir(),
            client.clone(),
            self.events.clone(),
        );
        let media = MediaStore::new(self.config.media_dir(), client.clone(), self.events.clone());
        {
            let media = media.clone();
            tokio::spawn(async move { media.trim().await });
        }
        let mut tasks = vec![
            self.watch_session_changes(&client, &meta),
            crate::spaces::watch(&client, avatars.clone(), self.events.clone()),
            crate::notifications::listen(&client, avatars.clone(), self.events.clone()).await,
            #[cfg(feature = "calls")]
            crate::calls::incoming(&client, self.events.clone()),
        ];
        let mut sync = SyncHandle::Classic;
        if !matches!(client.sliding_sync_version(), SlidingSyncVersion::None) {
            match SyncService::builder(client.clone())
                .with_offline_mode()
                .build()
                .await
            {
                Ok(service) => {
                    let service = Arc::new(service);
                    // Subscribe before starting, or the first state is missed.
                    tasks.push(watch_sliding_sync(service.clone(), self.events.clone()));
                    service.start().await;
                    let room_list = service.room_list_service();
                    let events = self.events.clone();
                    let avatars = avatars.clone();
                    tasks.push(Task::spawn(async move {
                        if let Err(error) =
                            room_list::run_sliding(room_list, avatars, events.clone()).await
                        {
                            events.error(&error);
                        }
                    }));
                    sync = SyncHandle::Sliding(service);
                }
                Err(error) => {
                    tracing::warn!(%error, "sliding sync unavailable, using classic sync");
                }
            }
        }
        if matches!(sync, SyncHandle::Classic) {
            let (changed_tx, changed_rx) = mpsc::unbounded_channel();
            tasks.push(Task::spawn(classic_sync(
                client.clone(),
                changed_tx,
                self.events.clone(),
            )));
            tasks.push(Task::spawn(room_list::run_classic(
                client.clone(),
                changed_rx,
                avatars.clone(),
                self.events.clone(),
            )));
        }

        let crypto = crate::crypto::Crypto::start(&client, &self.events);
        let chat = crate::chat::Chat::new(
            client.clone(),
            avatars.clone(),
            self.events.clone(),
            self.config.media_dir().join("previews"),
        );
        tasks.push(chat.start());
        self.session = Some(Session {
            profile_task: None,
            client,
            meta,
            avatars,
            media,
            voice: VoiceSession::default(),
            #[cfg(feature = "calls")]
            calls: crate::calls::Calls::default(),
            sync,
            room: None,
            thread: None,
            crypto,
            chat,
            qr_link: None,
            tasks,
        });
    }

    /// Persists refreshed tokens and reports a revoked session.
    fn watch_session_changes(&self, client: &Client, meta: &SessionMeta) -> Task {
        let mut changes = client.subscribe_to_session_changes();
        let client = client.clone();
        let config = self.config.clone();
        let store_id = meta.store_id.clone();
        let internal = self.internal.clone();
        Task::spawn(async move {
            loop {
                match changes.recv().await {
                    Ok(SessionChange::TokensRefreshed) => {
                        if let Err(error) =
                            session::persist_session(&config, &client, &store_id).await
                        {
                            tracing::error!(%error, "could not store refreshed tokens");
                        }
                    }
                    Ok(SessionChange::UnknownToken(_)) => {
                        let _ = internal.send(Internal::SessionExpired);
                        break;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    }

    /// Ends the session. With `server`, the device is logged out on the
    /// server first; local data is deleted in both cases.
    async fn logout(&mut self, server: bool) {
        self.login = None;
        let Some(mut session) = self.session.take() else {
            // Not logged in: still clear leftovers of a broken session.
            if let Err(error) = session::wipe(&self.config, None).await {
                self.events.error(&error);
            }
            self.events.emit(Event::Session(SessionState::LoggedOut));
            return;
        };
        session.stop().await;
        self.events.emit(Event::Sync(SyncState::Stopped));
        if server {
            match tokio::time::timeout(NETWORK_TIMEOUT, session.client.logout()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    // Still remove the local data: the user asked to leave.
                    tracing::warn!(%error, "server logout failed");
                }
                Err(_) => tracing::warn!("server logout timed out"),
            }
        }
        let store_id = session.meta.store_id.clone();
        // Close the store before deleting it.
        drop(session);
        if let Err(error) = session::wipe(&self.config, Some(&store_id)).await {
            // Leftover files are removed as orphans on the next start.
            tracing::warn!(%error, "could not delete all session data");
        }
        self.events.emit(Event::Session(SessionState::LoggedOut));
    }
}

enum LoginKind {
    Password {
        username: String,
        password: crate::Secret,
    },
    Browser {
        identity_provider: Option<String>,
    },
    Register,
    Qr,
}

fn get_room(client: &Client, room_id: &str) -> Result<matrix_sdk::Room, CoreError> {
    let room_id = RoomId::parse(room_id).map_err(|_| UserError::RoomNotFound)?;
    Ok(client.get_room(&room_id).ok_or(UserError::RoomNotFound)?)
}

fn open_room<'a>(session: &'a Session, room_id: &str) -> Result<&'a OpenRoom, CoreError> {
    let room = session.room.as_ref().ok_or(UserError::RoomNotOpen)?;
    room.check(room_id)?;
    Ok(room)
}

/// Runs `future` in the background and reports its error to the UI.
fn spawn_reporting(
    events: EventSink,
    future: impl Future<Output = Result<(), CoreError>> + Send + 'static,
) {
    tokio::spawn(async move {
        if let Err(error) = future.await {
            events.error(&error);
        }
    });
}

/// Mirrors the sync service state; restarts it after errors.
fn watch_sliding_sync(service: Arc<SyncService>, events: EventSink) -> Task {
    Task::spawn(async move {
        let mut states = service.state();
        let mut current = Some(states.get());
        while let Some(state) = match current.take() {
            Some(state) => Some(state),
            None => states.next().await,
        } {
            let mapped = match state {
                sync_service::State::Running => SyncState::Running(SyncMode::SlidingSync),
                sync_service::State::Offline => SyncState::Offline,
                sync_service::State::Error(error) => {
                    tracing::warn!(%error, "sync error, restarting");
                    events.emit(Event::Sync(SyncState::Offline));
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    service.start().await;
                    continue;
                }
                sync_service::State::Idle | sync_service::State::Terminated => continue,
            };
            if !events.emit(Event::Sync(mapped)) {
                break;
            }
        }
    })
}

/// Classic `/sync` loop with exponential back-off while offline. Sends the
/// IDs of rooms touched by each response to the room list.
async fn classic_sync(
    client: Client,
    changed: mpsc::UnboundedSender<Vec<matrix_sdk::ruma::OwnedRoomId>>,
    events: EventSink,
) {
    let settings = SyncSettings::default()
        .timeout(CLASSIC_SYNC_TIMEOUT)
        .filter(Filter::FilterDefinition(
            FilterDefinition::with_lazy_loading(),
        ));
    let mut stream = pin!(client.sync_stream(settings).await);
    let mut delay = Duration::from_secs(1);
    let mut online = false;
    while let Some(result) = stream.next().await {
        match result {
            Ok(response) => {
                delay = Duration::from_secs(1);
                if !online {
                    online = true;
                    events.emit(Event::Sync(SyncState::Running(SyncMode::Classic)));
                }
                let ids: Vec<_> = response.rooms.iter_all_room_ids().cloned().collect();
                if changed.send(ids).is_err() {
                    break;
                }
            }
            Err(error) => {
                if matches!(
                    CoreError::from(error).user_error(),
                    UserError::SessionExpired
                ) {
                    // The session watcher handles this.
                    break;
                }
                if online || delay == Duration::from_secs(1) {
                    online = false;
                    events.emit(Event::Sync(SyncState::Offline));
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(MAX_RETRY_DELAY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestBackend {
        backend: Option<BackendHandle>,
        events: EventReceiver,
        _dir: tempfile::TempDir,
    }

    fn start() -> Result<TestBackend, CoreError> {
        let dir = tempfile::tempdir()?;
        let (backend, events) = spawn_with(BackendConfig::in_dir(dir.path()))?;
        Ok(TestBackend {
            backend: Some(backend),
            events,
            _dir: dir,
        })
    }

    impl TestBackend {
        fn backend(&self) -> Result<&BackendHandle, CoreError> {
            self.backend.as_ref().ok_or(CoreError::BackendStopped)
        }

        fn shutdown(&mut self) -> Result<(), CoreError> {
            self.backend.take().map_or(Ok(()), BackendHandle::shutdown)
        }

        /// Receives the next event, failing the test instead of hanging forever.
        fn next(&mut self) -> Option<Event> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .ok()?;
            runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(30), self.events.recv())
                    .await
                    .ok()
                    .flatten()
            })
        }

        /// Skips `Ready` and the initial `Session(LoggedOut)`.
        fn ready(&mut self) {
            assert_eq!(self.next(), Some(Event::Ready));
            assert_eq!(self.next(), Some(Event::Session(SessionState::LoggedOut)));
        }
    }

    #[test]
    fn starts_with_ready_then_logged_out() -> Result<(), CoreError> {
        let mut test = start()?;
        test.ready();
        test.shutdown()
    }

    #[test]
    fn answers_ping_with_matching_pong() -> Result<(), CoreError> {
        let mut test = start()?;
        test.ready();

        test.backend()?.send(Command::Ping(7))?;
        test.backend()?.send(Command::Ping(42))?;
        assert_eq!(test.next(), Some(Event::Pong(7)));
        assert_eq!(test.next(), Some(Event::Pong(42)));
        test.shutdown()
    }

    #[test]
    fn shutdown_emits_stopped_and_closes_channel() -> Result<(), CoreError> {
        let mut test = start()?;
        test.ready();

        test.shutdown()?;
        assert_eq!(test.next(), Some(Event::Stopped));
        assert_eq!(test.next(), None);
        Ok(())
    }

    #[test]
    fn send_after_shutdown_command_fails() -> Result<(), CoreError> {
        let mut test = start()?;
        test.backend()?.send(Command::Shutdown)?;
        test.ready();
        assert_eq!(test.next(), Some(Event::Stopped));

        assert!(matches!(
            test.backend()?.send(Command::Ping(1)),
            Err(CoreError::BackendStopped)
        ));
        test.shutdown()
    }

    #[test]
    fn dropping_handle_stops_backend() -> Result<(), CoreError> {
        let mut test = start()?;
        test.ready();

        drop(test.backend.take());
        assert_eq!(test.next(), Some(Event::Stopped));
        assert_eq!(test.next(), None);
        Ok(())
    }

    #[test]
    fn stops_when_event_receiver_is_dropped() -> Result<(), CoreError> {
        let dir = tempfile::tempdir()?;
        let (backend, events) = spawn_with(BackendConfig::in_dir(dir.path()))?;
        drop(events);
        // The backend notices the closed event channel on its next event and
        // stops; shutdown must still join cleanly.
        let _ = backend.send(Command::Ping(1));
        backend.shutdown()
    }

    #[test]
    fn session_commands_need_login() -> Result<(), CoreError> {
        let mut test = start()?;
        test.ready();
        test.backend()?.send(Command::OpenRoom {
            room_id: "!a:b".to_owned(),
        })?;
        assert_eq!(test.next(), Some(Event::Error(UserError::NotLoggedIn)));
        test.backend()?.send(Command::Logout)?;
        assert_eq!(test.next(), Some(Event::Session(SessionState::LoggedOut)));
        test.shutdown()
    }

    #[test]
    fn unreachable_homeserver_is_reported() -> Result<(), CoreError> {
        let mut test = start()?;
        test.ready();
        // Port 9 (discard) on localhost: connection refused, no network needed.
        test.backend()?.send(Command::CheckHomeserver {
            server: "http://127.0.0.1:9".to_owned(),
        })?;
        assert!(matches!(
            test.next(),
            Some(Event::HomeserverCheckFailed {
                server,
                error: UserError::ServerUnreachable | UserError::HomeserverNotFound
            }) if server == "http://127.0.0.1:9"
        ));
        test.shutdown()
    }

    #[test]
    fn failed_login_cleans_up_its_store() -> Result<(), CoreError> {
        let dir = tempfile::tempdir()?;
        let config = BackendConfig::in_dir(dir.path());
        let (backend, events) = spawn_with(config.clone())?;
        let mut test = TestBackend {
            backend: Some(backend),
            events,
            _dir: dir,
        };
        test.ready();
        test.backend()?.send(Command::LoginPassword {
            server: "http://127.0.0.1:9".to_owned(),
            username: "alice".to_owned(),
            password: crate::Secret::new("pw"),
        })?;
        assert_eq!(test.next(), Some(Event::Session(SessionState::LoggingIn)));
        assert!(matches!(test.next(), Some(Event::Error(_))));
        assert_eq!(test.next(), Some(Event::Session(SessionState::LoggedOut)));
        let stores = config.data_dir.join("stores");
        let leftover = std::fs::read_dir(&stores).map_or(0, Iterator::count);
        assert_eq!(leftover, 0);
        test.shutdown()
    }
}

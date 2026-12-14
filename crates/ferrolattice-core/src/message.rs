//! The typed protocol between UI and backend.
//!
//! All data that reaches the UI is plain owned structs without SDK types, so
//! the UI crate does not depend on `matrix-sdk`. Lists (room list, timeline)
//! are delivered as incremental [`ListDiff`]s so the UI can update its models
//! in place instead of rebuilding them.

use std::{fmt, path::PathBuf};

pub use crate::error::UserError;
pub use crate::text::{Secret, Text};

mod chat;
mod crypto;
mod qr;
pub use chat::*;
pub use crypto::*;
pub use qr::*;

/// A single edit to the signed-in user's public Matrix profile.
#[derive(Clone, PartialEq, Eq)]
pub enum ProfileAction {
    /// Refresh the current values.
    Load,
    /// Set a non-empty display name.
    Rename(Text),
    /// Upload a square crop of a locally selected image.
    Picture(PathBuf),
    /// Clear the current picture.
    RemovePicture,
}

impl fmt::Debug for ProfileAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProfileAction(..)")
    }
}

/// A request from the UI to the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
    #[cfg(feature = "calls")]
    DeclineCall { room_id: String, event_id: String },
    #[cfg(feature = "calls")]
    StartCall { room_id: String, video: bool },
    #[cfg(feature = "calls")]
    EndCall,
    /// Refresh or edit the public profile.
    Profile(ProfileAction),
    /// Liveness check; the backend answers with [`Event::Pong`] carrying the same value.
    Ping(u64),
    /// Stop the backend. It answers with [`Event::Stopped`] and ends its thread.
    Shutdown,

    /// Look up a homeserver (`.well-known` discovery) and the login methods it
    /// offers. Answered with [`Event::HomeserverChecked`] or [`Event::HomeserverCheckFailed`].
    CheckHomeserver {
        /// A server name (`example.org`), a Matrix ID (`@alice:example.org`)
        /// or a homeserver URL (`https://matrix.example.org`).
        server: String,
    },
    /// Log in with user name and password.
    LoginPassword {
        /// Same forms as in [`Command::CheckHomeserver`].
        server: String,
        /// Local part (`alice`) or full Matrix ID (`@alice:example.org`).
        username: String,
        /// The password. Never logged.
        password: Secret,
    },
    /// Log in in the system browser: OAuth 2.0 (OIDC) if the server supports
    /// it, otherwise legacy single sign-on. The backend opens the browser and
    /// emits [`Event::LoginInBrowser`]; the browser redirects back to a
    /// listener on localhost.
    LoginBrowser {
        /// Same forms as in [`Command::CheckHomeserver`].
        server: String,
        /// Legacy SSO only: identity provider from
        /// [`HomeserverInfo::identity_providers`]; `None` lets the server ask.
        identity_provider: Option<String>,
    },
    /// Create an account on a homeserver offering OAuth account creation, then sign in.
    RegisterBrowser {
        /// Same forms as in [`Command::CheckHomeserver`].
        server: String,
    },
    /// Sign in by showing a QR code that a signed-in device scans
    /// ([`QrFlow::SignIn`]; see [`QrCommand`]). Only for servers with
    /// [`HomeserverInfo::supports_qr_login`]. Progress arrives as
    /// [`Event::Qr`], the result as [`Event::Session`]. [`Command::CancelLogin`]
    /// aborts it.
    LoginQr {
        /// Same forms as in [`Command::CheckHomeserver`].
        server: String,
    },
    /// Abort a running login (closes the localhost listener).
    CancelLogin,
    /// Log out on the server and delete all local data of the session
    /// (store, keyring entry, avatar cache).
    Logout,
    /// Delete all local data of the session without contacting the server,
    /// e.g. when the server is gone. The device stays listed on the server.
    RemoveSession,

    /// Join a room the user was invited to.
    AcceptInvite {
        /// The room ID.
        room_id: String,
    },
    /// Reject an invite.
    DeclineInvite {
        /// The room ID.
        room_id: String,
    },
    /// Leave a room the user has joined. The room disappears from the room
    /// list; on failure [`UserError::LeaveFailed`] is reported.
    LeaveRoom {
        /// The room ID.
        room_id: String,
    },

    /// Open a room's timeline. Only one room is open at a time; opening a
    /// room closes the previous one. Answered with [`Event::Timeline`]
    /// starting with a [`ListDiff::Reset`].
    OpenRoom {
        /// The room ID.
        room_id: String,
    },
    /// Close the open room and free its timeline.
    CloseRoom,
    /// Load older messages of the open room (when scrolling up).
    PaginateBackwards {
        /// The room ID; ignored if it is not the open room.
        room_id: String,
        /// How many events to request.
        count: u16,
    },
    /// Send a text message (Markdown) to the open room. It shows up at once as
    /// a local echo with [`SendState::Sending`].
    SendText {
        /// The room ID; must be the open room.
        room_id: String,
        /// The message text, Markdown formatted.
        body: Text,
    },
    /// Send plain text from a desktop notification without opening a timeline.
    QuickReply {
        /// The joined room that triggered the notification.
        room_id: String,
        /// The reply entered by the user.
        body: Text,
    },
    /// Change the Matrix push rules for a room.
    SetMuted {
        /// The joined room.
        room_id: String,
        /// Whether to suppress notifications.
        muted: bool,
    },
    /// Retry a message whose [`SendState`] is [`SendState::Failed`].
    RetrySend {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`MessageItem::transaction_id`] of the failed local echo.
        transaction_id: String,
    },
    /// Discard a message that has not been sent yet.
    CancelSend {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`MessageItem::transaction_id`] of the local echo.
        transaction_id: String,
    },
    /// Send a read receipt for the newest event of a joined room.
    MarkAsRead { room_id: String },
    /// Toggle a chat's manual unread marker.
    SetUnread { room_id: String, unread: bool },
    /// Update the Matrix favourite tag.
    SetPinned { room_id: String, pinned: bool },
    /// Update the Ferrolattice archive tag.
    SetArchived { room_id: String, archived: bool },
    /// Tell the others in the room whether the user is typing.
    SetTyping {
        /// The room ID; must be the open room.
        room_id: String,
        /// `true` while typing; the server times out after a while, so send
        /// it again every few seconds while typing continues.
        typing: bool,
    },

    /// End-to-end encryption: verification, recovery key, devices.
    Crypto(CryptoCommand),
    /// QR code sign-in and device linking after the flow was started.
    Qr(QrCommand),
    // ---- Media, reactions, replies (Prompt 5) ----
    /// Upload a file (image, video, audio or any other file) to the open
    /// room. Encrypted rooms get an encrypted upload. The message shows up
    /// as a local echo with [`MediaInfo::upload_progress`].
    SendMedia {
        /// The room ID; must be the open room.
        room_id: String,
        /// The file to send.
        path: PathBuf,
        /// Optional caption.
        caption: Option<Text>,
        /// [`TimelineItem::id`] of the message to reply to.
        reply_to: Option<String>,
    },
    /// Start recording a voice message from the default microphone. Answered
    /// with [`Event::VoiceRecording`] about every 100 ms until
    /// [`Command::StopVoiceRecording`].
    StartVoiceRecording,
    /// Stop recording. With `send` the recording goes to the open room as a
    /// voice message (Opus in Ogg, with waveform), otherwise it is discarded.
    StopVoiceRecording {
        /// Send (`true`) or discard (`false`) the recording.
        send: bool,
        /// The room ID; must be the open room when sending.
        room_id: String,
        /// [`TimelineItem::id`] of the message to reply to.
        reply_to: Option<String>,
    },
    /// Make a media message available as a local file. Answered with
    /// [`Event::MediaFetched`].
    FetchMedia {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the message.
        item_id: String,
        /// What the file is needed for.
        purpose: MediaPurpose,
    },
    /// Play a voice message (replaces any current playback). Answered with
    /// [`Event::VoicePlayback`].
    PlayVoice {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the voice message.
        item_id: String,
        /// Playback speed.
        speed: VoiceSpeed,
    },
    /// Pause the current voice playback.
    PauseVoice,
    /// Change the speed of the current voice playback.
    SetVoiceSpeed {
        /// Playback speed.
        speed: VoiceSpeed,
    },
    /// Add the user's reaction `key` (an emoji) to a message, or remove it if
    /// the user already reacted with it.
    ToggleReaction {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the message.
        item_id: String,
        /// The emoji.
        key: String,
    },
    /// Send a text message (Markdown) as a reply to another message.
    SendReply {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the message to reply to.
        item_id: String,
        /// The reply text.
        body: Text,
    },
    /// Replace the text (or caption) of one of the user's own messages.
    EditMessage {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the message.
        item_id: String,
        /// The new text, Markdown formatted.
        body: Text,
    },
    /// Send a poll (MSC3381) to the open room.
    CreatePoll {
        /// The room ID; must be the open room.
        room_id: String,
        /// The question.
        question: Text,
        /// 2 to 20 answers.
        answers: Vec<Text>,
        /// Show results while the poll runs.
        disclosed: bool,
    },
    /// Vote in a poll. In polls with one choice this replaces the user's
    /// vote, otherwise the answer is toggled (up to
    /// [`PollInfo::max_selections`]).
    VotePoll {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the poll.
        item_id: String,
        /// [`PollAnswer::id`].
        answer_id: String,
    },
    /// End a poll the user created.
    EndPoll {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the poll.
        item_id: String,
    },
    /// Delete a message (redaction). Local echoes are cancelled instead.
    Redact {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the message.
        item_id: String,
    },
    /// Send a copy of a message to another room.
    Forward {
        /// The room ID; must be the open room.
        room_id: String,
        /// [`TimelineItem::id`] of the message.
        item_id: String,
        /// The room that receives the copy.
        target_room_id: String,
    },
    // ---- Spaces and threads (Prompt 8) ----
    /// List the rooms inside a space, including ones the user has not joined.
    /// Answered with [`Event::SpaceChildren`].
    BrowseSpace {
        /// The space's room ID.
        space_id: String,
    },
    /// Join a room found with [`Command::BrowseSpace`]. Answered with
    /// [`Event::SpaceRoomJoined`].
    JoinSpaceRoom {
        /// The room to join.
        room_id: String,
        /// [`SpaceChild::via`] of the room.
        via: Vec<String>,
    },
    /// Open the thread that starts at a message of the open room. Only one
    /// thread is open at a time. Answered with [`Event::ThreadTimeline`]
    /// starting with a [`ListDiff::Reset`].
    OpenThread {
        /// The room ID; must be the open room.
        room_id: String,
        /// Event ID of the message that starts the thread
        /// ([`MessageItem::event_id`]).
        root_event_id: String,
    },
    /// Close the open thread and free its timeline.
    CloseThread,
    /// Send a text message (Markdown) into the open thread.
    SendThreadText {
        /// The room ID; must be the open room.
        room_id: String,
        /// The message text, Markdown formatted.
        body: Text,
    },
    /// Send a read receipt for the newest message of the open thread.
    MarkThreadAsRead {
        /// The room ID; must be the open room.
        room_id: String,
    },
    /// List the threads of a joined room, newest activity first. Answered
    /// with [`Event::ThreadList`].
    LoadThreads {
        /// The room ID.
        room_id: String,
    },
    // ---- People and chat management ----
    /// User search, new chats, members, moderation, drafts, link previews.
    Chat(ChatCommand),
}

/// What a fetched media file is needed for ([`Command::FetchMedia`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MediaPurpose {
    /// Show an image in the viewer: the result is downscaled to at most
    /// 2560 px so large photos stay cheap in memory.
    View,
    /// Open with the system's default program (videos, files).
    Open,
    /// Copy to the given path (a file dialog result).
    SaveTo(PathBuf),
    /// Download (if needed) and show in the file manager.
    ShowInFolder,
}

/// A notification from the backend to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    #[cfg(feature = "calls")]
    IncomingCall { room_id: String, event_id: String },
    #[cfg(feature = "calls")]
    RingEnded { event_id: String },
    #[cfg(feature = "calls")]
    CallAvailable { room_id: String, available: bool },
    #[cfg(feature = "calls")]
    CallEnded { failed: bool },
    /// Public display name and avatar URI after loading or editing the profile.
    OwnProfile(Result<(Option<Text>, Option<String>), UserError>),
    /// The backend has started and is ready to accept commands.
    Ready,
    /// Answer to [`Command::Ping`].
    Pong(u64),
    /// The backend has stopped; no further events follow.
    Stopped,

    /// The login state changed. The first one follows [`Event::Ready`].
    Session(SessionState),
    /// Answer to [`Command::CheckHomeserver`].
    HomeserverChecked(HomeserverInfo),
    /// Discovery failed for this input.
    HomeserverCheckFailed {
        /// What the user typed.
        server: String,
        /// Reason discovery failed.
        error: UserError,
    },
    /// A browser login is waiting for the user. Show a hint and, in case the
    /// browser did not open, the URL to copy.
    LoginInBrowser {
        /// The URL that was opened.
        url: String,
    },
    /// The sync connection state changed.
    Sync(SyncState),

    /// A new message selected by the account's Matrix push rules.
    Notification {
        /// The room to open or reply to.
        room_id: String,
        /// Sender display name or Matrix ID.
        sender: Text,
        /// Plain-text preview. Empty if the event could not be decrypted.
        body: Text,
        /// Cached sender avatar, if available.
        avatar: Option<PathBuf>,
        /// An explicit mention or highlight requested by a push rule.
        mentions_me: bool,
        /// The matching rule requests a sound.
        sound: bool,
    },
    /// Changes to the room list, in order. Sorted by recent activity.
    RoomList(Vec<ListDiff<RoomSummary>>),
    /// Changes to the open room's timeline, oldest item first. Opening a room
    /// starts with a [`ListDiff::Reset`].
    Timeline {
        /// The open room.
        room_id: String,
        /// The changes, in order.
        diffs: Vec<ListDiff<TimelineItem>>,
    },
    /// Back-pagination state of the open room.
    Pagination {
        /// The open room.
        room_id: String,
        /// The new state.
        state: PaginationState,
    },
    /// Who is typing in the open room (never includes the user).
    Typing {
        /// The open room.
        room_id: String,
        /// The typing users; empty when nobody types.
        users: Vec<UserRef>,
    },
    /// An avatar was downloaded into the disk cache. Applies to every item
    /// whose avatar URL equals `mxc_uri`.
    AvatarLoaded {
        /// The `mxc://` URI from [`RoomSummary::avatar_url`] or [`UserRef::avatar_url`].
        mxc_uri: String,
        /// Image file in the cache directory.
        path: PathBuf,
    },
    /// Something failed; show a message for the given error.
    Error(UserError),

    /// End-to-end encryption: status, verification, recovery key, devices.
    Crypto(CryptoEvent),
    /// Progress of QR code sign-in or device linking.
    Qr(QrEvent),
    // ---- Media (Prompt 5) ----
    /// A thumbnail of an image or video was written to the disk cache. Applies
    /// to every message whose [`MediaInfo::source`] equals `source`.
    MediaThumbnail {
        /// [`MediaInfo::source`].
        source: String,
        /// Small image file (at most 360 px) in the cache directory.
        path: PathBuf,
    },
    /// Answer to [`Command::FetchMedia`]. `path` is `None` if it failed (an
    /// [`Event::Error`] follows).
    MediaFetched {
        /// [`TimelineItem::id`] of the message.
        item_id: String,
        /// What was asked for.
        purpose: MediaPurpose,
        /// The local file; for [`MediaPurpose::View`] the downscaled copy.
        path: Option<PathBuf>,
    },
    // ---- Spaces and threads (Prompt 8) ----
    /// The joined spaces, parents before their children. Sent whenever the
    /// space structure changes; replaces the previous list.
    Spaces(Vec<SpaceSummary>),
    /// Rooms of a space ([`Command::BrowseSpace`]), joined or not.
    SpaceChildren {
        /// The space.
        space_id: String,
        /// Everything loaded so far.
        children: Vec<SpaceChild>,
        /// No more pages follow.
        complete: bool,
    },
    /// [`Command::JoinSpaceRoom`] succeeded.
    SpaceRoomJoined {
        /// The room that was joined.
        room_id: String,
    },
    /// Changes to the open thread, oldest item first; the root message is the
    /// first message. Starts with a [`ListDiff::Reset`].
    ThreadTimeline {
        /// The room of the thread.
        room_id: String,
        /// Event ID of the thread root.
        root_id: String,
        /// The changes, in order.
        diffs: Vec<ListDiff<TimelineItem>>,
    },
    /// Answer to [`Command::LoadThreads`].
    ThreadList {
        /// The room.
        room_id: String,
        /// The threads, newest activity first.
        threads: Vec<ThreadEntry>,
    },
    /// Progress of the voice recording.
    VoiceRecording {
        /// Time recorded so far.
        elapsed_ms: u64,
        /// Current input level, 0 to 100.
        level: u8,
    },
    /// State of the voice playback.
    VoicePlayback {
        /// [`TimelineItem::id`] of the playing message.
        item_id: String,
        /// New state.
        state: VoiceState,
        /// Position in the message.
        position_ms: u64,
    },
    // ---- People and chat management ----
    /// Answers to [`Command::Chat`] and related updates.
    Chat(ChatEvent),
}

/// Playback speed of voice messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceSpeed {
    /// 1×.
    #[default]
    Normal,
    /// 1.5×.
    Fast,
    /// 2×.
    Faster,
}

impl VoiceSpeed {
    /// The speed factor.
    #[must_use]
    pub fn factor(self) -> f32 {
        match self {
            Self::Normal => 1.0,
            Self::Fast => 1.5,
            Self::Faster => 2.0,
        }
    }
}

/// State of the voice message player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoiceState {
    /// Playing.
    Playing,
    /// Paused (by [`Command::PauseVoice`]).
    Paused,
    /// Reached the end, or could not be played.
    Finished,
}

/// Login state of the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionState {
    /// No session is stored; show the login screen.
    LoggedOut,
    /// A stored session is being restored.
    Restoring,
    /// A login is in progress.
    LoggingIn,
    /// Logged in; syncing starts.
    LoggedIn(SessionInfo),
}

/// The logged-in account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    /// The full Matrix ID, e.g. `@alice:example.org`.
    pub user_id: String,
    /// This device's ID.
    pub device_id: String,
    /// The homeserver URL.
    pub homeserver: String,
}

/// Result of [`Command::CheckHomeserver`].
// Flat flags bind directly to UI properties.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeserverInfo {
    /// What the user typed.
    pub server: String,
    /// The discovered homeserver URL.
    pub homeserver_url: String,
    /// Password login is possible.
    pub supports_password: bool,
    /// Browser login via OAuth 2.0 / OIDC (next-generation auth) is possible.
    pub supports_oauth: bool,
    /// OAuth authorizations can ask the provider to create an account.
    pub supports_registration: bool,
    /// Legacy single sign-on is possible.
    pub supports_sso: bool,
    /// Legacy SSO identity providers (may be empty even if SSO works).
    pub identity_providers: Vec<IdentityProvider>,
    /// QR code sign-in and device linking work (OAuth 2.0 plus MSC4108).
    pub supports_qr_login: bool,
    /// The server supports sliding sync; otherwise the slower classic sync is used.
    pub supports_sliding_sync: bool,
}

/// A legacy SSO identity provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityProvider {
    /// Pass this to [`Command::LoginBrowser`].
    pub id: String,
    /// Human-readable name, e.g. "GitHub".
    pub name: String,
}

/// State of the connection to the homeserver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SyncState {
    /// Sync is starting.
    Starting,
    /// Sync is running.
    Running(SyncMode),
    /// The server cannot be reached; the backend keeps retrying.
    Offline,
    /// Sync stopped (logout).
    Stopped,
}

/// Which sync protocol is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Simplified sliding sync (MSC4186) via the room list service.
    SlidingSync,
    /// Classic `/sync`, used when the server lacks sliding sync.
    Classic,
}

/// Back-pagination state of the open room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PaginationState {
    /// Not loading; older messages may exist.
    Idle,
    /// Older messages are being loaded.
    Loading,
    /// The start of the room has been reached.
    ReachedStart,
}

/// One change to a list, mirroring `eyeball_im::VectorDiff`.
///
/// Apply the diffs of one event in order; [`ListDiff::apply`] shows the
/// semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ListDiff<T> {
    /// Append the items at the end.
    Append(Vec<T>),
    /// Remove all items.
    Clear,
    /// Insert an item at the front.
    PushFront(T),
    /// Append an item.
    PushBack(T),
    /// Remove the first item.
    PopFront,
    /// Remove the last item.
    PopBack,
    /// Insert an item at `index`.
    Insert {
        /// Position of the new item.
        index: usize,
        /// The item.
        value: T,
    },
    /// Replace the item at `index`.
    Set {
        /// Position of the replaced item.
        index: usize,
        /// The new item.
        value: T,
    },
    /// Remove the item at `index`.
    Remove {
        /// Position of the removed item.
        index: usize,
    },
    /// Keep only the first `length` items.
    Truncate {
        /// The new length.
        length: usize,
    },
    /// Replace the whole list.
    Reset(Vec<T>),
}

impl<T> ListDiff<T> {
    /// Applies the change to `list`. Out-of-range indices are ignored, so a
    /// diff never panics.
    pub fn apply(self, list: &mut Vec<T>) {
        match self {
            Self::Append(values) => list.extend(values),
            Self::Clear => list.clear(),
            Self::PushFront(value) => list.insert(0, value),
            Self::PushBack(value) => list.push(value),
            Self::PopFront => {
                if !list.is_empty() {
                    list.remove(0);
                }
            }
            Self::PopBack => {
                list.pop();
            }
            Self::Insert { index, value } => {
                if index <= list.len() {
                    list.insert(index, value);
                }
            }
            Self::Set { index, value } => {
                if let Some(slot) = list.get_mut(index) {
                    *slot = value;
                }
            }
            Self::Remove { index } => {
                if index < list.len() {
                    list.remove(index);
                }
            }
            Self::Truncate { length } => list.truncate(length),
            Self::Reset(values) => *list = values,
        }
    }

    /// Converts the items with `f`, keeping the operation.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> ListDiff<U> {
        match self {
            Self::Append(values) => ListDiff::Append(values.into_iter().map(f).collect()),
            Self::Clear => ListDiff::Clear,
            Self::PushFront(value) => ListDiff::PushFront(f(value)),
            Self::PushBack(value) => ListDiff::PushBack(f(value)),
            Self::PopFront => ListDiff::PopFront,
            Self::PopBack => ListDiff::PopBack,
            Self::Insert { index, value } => ListDiff::Insert {
                index,
                value: f(value),
            },
            Self::Set { index, value } => ListDiff::Set {
                index,
                value: f(value),
            },
            Self::Remove { index } => ListDiff::Remove { index },
            Self::Truncate { length } => ListDiff::Truncate { length },
            Self::Reset(values) => ListDiff::Reset(values.into_iter().map(f).collect()),
        }
    }
}

/// A user as shown next to a message or in the typing indicator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserRef {
    /// The Matrix ID.
    pub user_id: String,
    /// Display name, if known.
    pub display_name: Option<String>,
    /// `mxc://` avatar URI, if any; the file arrives via [`Event::AvatarLoaded`].
    pub avatar_url: Option<String>,
}

/// One entry of the room list.
// Flat flags bind directly to UI properties.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomSummary {
    /// Stable ID; use it to match entries across diffs.
    pub room_id: String,
    /// Display name (computed from members for unnamed rooms).
    pub name: String,
    /// `mxc://` avatar URI; the file arrives via [`Event::AvatarLoaded`]
    /// unless [`Self::avatar_path`] is already set.
    pub avatar_url: Option<String>,
    /// Cached avatar file, if already on disk.
    pub avatar_path: Option<PathBuf>,
    /// The user is invited and has not joined yet.
    pub is_invite: bool,
    /// Who sent the invite, for invites.
    pub inviter: Option<UserRef>,
    /// Direct chat with one person.
    pub is_direct: bool,
    /// Whether messages are end-to-end encrypted, once known from sync.
    pub is_encrypted: Option<bool>,
    /// Unread messages (as computed by the client).
    pub unread_messages: u64,
    /// Unread mentions of the user.
    pub unread_mentions: u64,
    /// Unread notifications.
    pub unread_notifications: u64,
    /// The user marked the room as unread manually.
    pub marked_unread: bool,
    /// Notifications for the room are muted.
    pub is_muted: bool,
    /// Pinned with the Matrix favourite tag.
    pub is_pinned: bool,
    /// Archived with a Ferrolattice room tag stored by the homeserver.
    pub is_archived: bool,
    /// Preview of the newest message.
    pub last_message: Option<LastMessage>,
    /// Time of the newest activity, milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
}

/// Preview of a room's newest message for the room list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastMessage {
    /// Who sent it.
    pub sender: UserRef,
    /// The user sent it.
    pub is_own: bool,
    /// What it is.
    pub content: MessageContent,
    /// Sending state, for the user's own messages.
    pub send_state: SendState,
}

/// One entry of a room timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineItem {
    /// Stable ID of the item, also across a local echo becoming a remote
    /// event; use it to match items across diffs.
    pub id: String,
    /// What the item is.
    pub kind: TimelineItemKind,
}

/// The kinds of timeline items.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[allow(clippy::large_enum_variant)]
pub enum TimelineItemKind {
    /// A message (or message-like event).
    Message(MessageItem),
    /// A state change, e.g. someone joined.
    StateChange(StateChangeItem),
    /// Divider before the first item of a day; local midnight-ish timestamp
    /// in milliseconds since the Unix epoch.
    DateDivider {
        /// A timestamp within that day.
        timestamp_ms: u64,
    },
    /// The user's read marker ("unread messages" line).
    ReadMarker,
    /// The very start of the room; nothing older exists.
    TimelineStart,
}

/// A message in the timeline.
// Flat flags bind directly to UI properties.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageItem {
    /// Server event ID, once known.
    pub event_id: Option<String>,
    /// Transaction ID while the message is a local echo; needed for
    /// [`Command::RetrySend`] and [`Command::CancelSend`].
    pub transaction_id: Option<String>,
    /// The sender.
    pub sender: UserRef,
    /// Sent by the user.
    pub is_own: bool,
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    /// The content.
    pub content: MessageContent,
    /// The message was edited.
    pub edited: bool,
    /// Sending state of the user's own messages.
    pub send_state: SendState,
    /// Users (other than the sender and the user) whose read receipt points
    /// at this message.
    pub read_by: Vec<String>,
    /// Reactions, one entry per emoji, in the order they first appeared.
    pub reactions: Vec<Reaction>,
    /// The message this one replies to.
    pub reply_to: Option<ReplyPreview>,
    /// The user may edit this message (own text messages and captions).
    pub editable: bool,
    /// Number of replies if the message starts a thread, else 0. Replies are
    /// not part of the room timeline; see [`Command::OpenThread`].
    pub thread_replies: u32,
    /// The message mentions the user (intentional mention or a push rule
    /// asked to highlight it).
    pub mentions_me: bool,
}

/// All reactions with the same emoji on a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    /// The emoji.
    pub key: String,
    /// How many people reacted with it.
    pub count: u32,
    /// The user is one of them.
    pub own: bool,
}

/// The quoted original of a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyPreview {
    /// Event ID of the original; matches [`MessageItem::event_id`] of the
    /// message to jump to.
    pub event_id: String,
    /// Who wrote the original; `None` while it has not been loaded.
    pub sender: Option<UserRef>,
    /// Start of the original text (or file name); empty if not loaded.
    pub body: Text,
    /// The original is a media message of this kind.
    pub media: Option<MediaKind>,
}

/// Content of a message.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MessageContent {
    /// Text; `html` holds the formatted version if the sender sent one.
    Text {
        /// Plain text body.
        body: Text,
        /// Sanitizable HTML (`org.matrix.custom.html`), if any.
        html: Option<Text>,
    },
    /// A `/me` action ("* alice waves").
    Emote {
        /// Plain text body.
        body: Text,
    },
    /// A bot / server notice.
    Notice {
        /// Plain text body.
        body: Text,
    },
    /// Image, video, audio, voice message, file or sticker.
    Media {
        /// Fallback body: the caption, or else the file name.
        body: Text,
        /// Details for showing and fetching it.
        info: MediaInfo,
    },
    /// The message was deleted.
    Redacted,
    /// Encrypted message that could not be decrypted (yet).
    UnableToDecrypt {
        /// Why, for the explanation shown to the user.
        reason: UtdReason,
    },
    /// A poll (MSC3381) with its current results.
    Poll(PollInfo),
    /// A shared position (`m.location`).
    Location(LocationInfo),
    /// A live location share (beacon); shown as a plain note.
    LiveLocation,
    /// Any other event type the client does not display yet.
    Unsupported {
        /// The Matrix event type, e.g. `m.poll.start`.
        event_type: String,
    },
}

// Manual impl: never print message texts into logs.
impl fmt::Debug for MessageContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text { body, html } => f
                .debug_struct("Text")
                .field("body", body)
                .field("html", &html.is_some())
                .finish(),
            Self::Emote { body } => f.debug_struct("Emote").field("body", body).finish(),
            Self::Notice { body } => f.debug_struct("Notice").field("body", body).finish(),
            Self::Media { body, info } => f
                .debug_struct("Media")
                .field("body", body)
                .field("kind", &info.kind)
                .finish(),
            Self::Poll(poll) => f
                .debug_struct("Poll")
                .field("answers", &poll.answers.len())
                .field("ended", &poll.ended)
                .finish(),
            Self::Location(_) => f.write_str("Location"),
            Self::LiveLocation => f.write_str("LiveLocation"),
            Self::Redacted => f.write_str("Redacted"),
            Self::UnableToDecrypt { reason } => f
                .debug_struct("UnableToDecrypt")
                .field("reason", reason)
                .finish(),
            Self::Unsupported { event_type } => f
                .debug_struct("Unsupported")
                .field("event_type", event_type)
                .finish(),
        }
    }
}

/// A poll as shown in the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollInfo {
    /// The question.
    pub question: Text,
    /// The answers in the order the creator gave them.
    pub answers: Vec<PollAnswer>,
    /// Results are visible while the poll runs (`org.matrix.msc3381.poll.kind`
    /// "disclosed"); undisclosed polls show them only after the end.
    pub disclosed: bool,
    /// The creator ended the poll; no more votes count.
    pub ended: bool,
    /// How many answers one person may choose (at least 1).
    pub max_selections: u32,
    /// Number of people who voted (also shown for undisclosed polls).
    pub voters: u32,
    /// The user is the creator and the poll is still open.
    pub can_end: bool,
}

impl PollInfo {
    /// Per-answer counts and the winner are shown.
    #[must_use]
    pub fn results_visible(&self) -> bool {
        self.disclosed || self.ended
    }
}

/// One answer of a poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollAnswer {
    /// Identifier used when voting ([`Command::VotePoll::answer_id`]).
    pub id: String,
    /// The answer text.
    pub text: Text,
    /// Votes for this answer; 0 while results are hidden
    /// ([`PollInfo::results_visible`]).
    pub votes: u32,
    /// The user chose this answer.
    pub own: bool,
}

/// A shared location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationInfo {
    /// Latitude in millionths of a degree (-90 to 90 degrees).
    pub latitude_e6: i32,
    /// Longitude in millionths of a degree (-180 to 180 degrees).
    pub longitude_e6: i32,
    /// The sender's description ("Big Ben"), empty if none.
    pub description: Text,
}

/// What kind of file a media message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MediaKind {
    /// A picture.
    Image,
    /// A video; shown as thumbnail, played by the system player.
    Video,
    /// An audio file (not a voice message).
    Audio,
    /// A voice message (MSC3245).
    Voice,
    /// Any other file.
    File,
    /// A sticker.
    Sticker,
}

/// Details of a media message. `Debug` hides the file name.
#[derive(Clone, PartialEq, Eq)]
pub struct MediaInfo {
    /// What it is.
    pub kind: MediaKind,
    /// File name.
    pub file_name: String,
    /// Caption, if the sender wrote one.
    pub caption: Option<Text>,
    /// MIME type, if known.
    pub mime: Option<String>,
    /// Size in bytes, if known.
    pub size: Option<u64>,
    /// Pixel width of images and videos.
    pub width: Option<u32>,
    /// Pixel height of images and videos.
    pub height: Option<u32>,
    /// Length of videos, audio and voice messages.
    pub duration_ms: Option<u64>,
    /// Voice messages: loudness over time, 0 to 255 per bar.
    pub waveform: Vec<u8>,
    /// `mxc://` URI of the file; key of [`Event::MediaThumbnail`].
    pub source: String,
    /// Upload progress in percent of a message that is being sent.
    pub upload_progress: Option<u8>,
}

// Manual impl: file names are message content.
impl fmt::Debug for MediaInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaInfo")
            .field("kind", &self.kind)
            .field("caption", &self.caption)
            .field("mime", &self.mime)
            .field("size", &self.size)
            .field("upload_progress", &self.upload_progress)
            .finish_non_exhaustive()
    }
}

/// Sending state of the user's own message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SendState {
    /// Arrived on the server (or not the user's message).
    Sent,
    /// Local echo, not yet on the server.
    Sending,
    /// Sending failed; offer [`Command::RetrySend`].
    Failed {
        /// The backend will retry by itself once the connection is back;
        /// `false` means only a manual retry helps.
        will_retry: bool,
    },
}

/// A state change shown as a small centered line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChangeItem {
    /// Who made the change.
    pub sender: UserRef,
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    /// What changed.
    pub change: StateChange,
}

/// The state changes the UI can describe.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateChange {
    /// A membership change of `user`.
    Membership {
        /// The affected user.
        user: UserRef,
        /// What happened.
        change: MembershipChange,
    },
    /// A user changed display name or avatar.
    Profile {
        /// The affected user.
        user: UserRef,
        /// New display name, if it changed.
        new_display_name: Option<String>,
        /// The avatar changed.
        avatar_changed: bool,
    },
    /// The room was created.
    RoomCreated,
    /// The room name changed.
    RoomName {
        /// The new name (`None` if removed).
        name: Option<String>,
    },
    /// The room topic changed.
    RoomTopic,
    /// The room avatar changed.
    RoomAvatar,
    /// Encryption was enabled.
    EncryptionEnabled,
    /// Any other state event.
    Other {
        /// The Matrix event type.
        event_type: String,
    },
}

/// Kinds of membership changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MembershipChange {
    /// Joined.
    Joined,
    /// Left.
    Left,
    /// Was invited.
    Invited,
    /// Invite was rejected.
    InviteRejected,
    /// Invite was withdrawn.
    InviteRevoked,
    /// Was kicked.
    Kicked,
    /// Was banned.
    Banned,
    /// Was unbanned.
    Unbanned,
    /// Asked to join.
    Knocked,
    /// Anything else.
    Other,
}

/// A space the user has joined, with everything that belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceSummary {
    /// The space's room ID.
    pub room_id: String,
    /// Display name.
    pub name: String,
    /// `mxc://` avatar URI; the file arrives via [`Event::AvatarLoaded`]
    /// unless [`Self::avatar_path`] is already set.
    pub avatar_url: Option<String>,
    /// Cached avatar file, if already on disk.
    pub avatar_path: Option<PathBuf>,
    /// The joined space that contains this one, if any.
    pub parent_id: Option<String>,
    /// Nesting level: 0 for top-level spaces.
    pub depth: u8,
    /// All rooms (not spaces) in this space and its sub-spaces. Filter the
    /// room list with it.
    pub room_ids: Vec<String>,
}

/// A room or sub-space listed in a space's hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceChild {
    /// The room ID.
    pub room_id: String,
    /// Display name.
    pub name: String,
    /// Topic, if any.
    pub topic: Option<String>,
    /// `mxc://` avatar URI.
    pub avatar_url: Option<String>,
    /// The child is itself a space.
    pub is_space: bool,
    /// Number of people in it.
    pub member_count: u64,
    /// The user has joined it already.
    pub joined: bool,
    /// The space's admins recommend joining it.
    pub suggested: bool,
    /// Servers to join through; hand it to [`Command::JoinSpaceRoom`].
    pub via: Vec<String>,
}

/// One thread of a room, for the thread list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadEntry {
    /// Event ID of the root message; pass it to [`Command::OpenThread`].
    pub root_id: String,
    /// Who wrote the root message.
    pub root_sender: UserRef,
    /// The root message.
    pub root: MessageContent,
    /// Number of replies.
    pub replies: u32,
    /// Who wrote the newest reply.
    pub latest_sender: Option<UserRef>,
    /// The newest reply.
    pub latest: Option<MessageContent>,
    /// Time of the newest reply (or the root), milliseconds since the epoch.
    pub timestamp_ms: u64,
    /// The newest reply is from somebody else and the user has not read it.
    pub unread: bool,
}

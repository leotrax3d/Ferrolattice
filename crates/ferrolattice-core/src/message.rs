//! The typed protocol between UI and backend.
//!
//! All data that reaches the UI is plain owned structs without SDK types, so
//! the UI crate does not depend on `matrix-sdk`. Lists (room list, timeline)
//! are delivered as incremental [`ListDiff`]s so the UI can update its models
//! in place instead of rebuilding them.

use std::{fmt, path::PathBuf};

pub use crate::error::UserError;
pub use crate::text::{Secret, Text};

mod crypto;
pub use crypto::*;

/// A request from the UI to the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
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
    /// Send a read receipt for the newest event of the open room.
    MarkAsRead {
        /// The room ID; must be the open room.
        room_id: String,
    },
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
}

/// A notification from the backend to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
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
    /// Messages are end-to-end encrypted.
    pub is_encrypted: bool,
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
    /// Image, video, audio or file; shown as a placeholder until media
    /// support (Prompt 5).
    Media {
        /// Fallback body, usually the file name.
        body: Text,
    },
    /// The message was deleted.
    Redacted,
    /// Encrypted message that could not be decrypted (yet).
    UnableToDecrypt {
        /// Why, for the explanation shown to the user.
        reason: UtdReason,
    },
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
            Self::Media { body } => f.debug_struct("Media").field("body", body).finish(),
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

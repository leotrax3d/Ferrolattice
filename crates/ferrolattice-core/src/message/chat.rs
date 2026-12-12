//! Commands and events for people and chat management: user search, new
//! direct chats and groups, invites, chat details and members, moderation,
//! ignored users, drafts and link previews.

use std::{fmt, path::PathBuf};

use super::{Text, UserRef};

/// A people / chat management request ([`super::Command::Chat`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChatCommand {
    /// Search the homeserver's user directory. Answered with
    /// [`ChatEvent::UserSearch`]. A full Matrix ID is always part of the
    /// result, even if the directory does not know it.
    SearchUsers {
        /// What the user typed (never logged).
        query: Text,
    },
    /// Open the direct chat with a person: reuses an existing one (`m.direct`)
    /// or creates a new encrypted one. Answered with [`ChatEvent::ChatReady`].
    StartDirectChat {
        /// The person's Matrix ID.
        user_id: String,
    },
    /// Create a group chat. Answered with [`ChatEvent::ChatReady`].
    CreateGroup(NewGroup),
    /// Invite people to a joined chat. Answered with [`ChatEvent::Invited`].
    InviteUsers {
        /// The chat.
        room_id: String,
        /// Matrix IDs to invite.
        user_ids: Vec<String>,
    },
    /// Load the details of a chat. Answered with [`ChatEvent::RoomInfo`].
    LoadRoomInfo {
        /// The chat.
        room_id: String,
    },
    /// Load the members (joined and invited) of a chat. Answered with
    /// [`ChatEvent::Members`].
    LoadMembers {
        /// The chat.
        room_id: String,
    },
    /// Rename a chat (needs the permission).
    SetRoomName {
        /// The chat.
        room_id: String,
        /// The new name.
        name: String,
    },
    /// Change the description of a chat (needs the permission).
    SetRoomTopic {
        /// The chat.
        room_id: String,
        /// The new description; empty removes it.
        topic: String,
    },
    /// Change the picture of a chat (needs the permission).
    SetRoomAvatar {
        /// The chat.
        room_id: String,
        /// An image file; `None` removes the picture.
        path: Option<PathBuf>,
    },
    /// Leave a chat. Answered with [`ChatEvent::Left`].
    LeaveRoom {
        /// The chat.
        room_id: String,
    },
    /// Remove a member from a chat.
    KickUser {
        /// The chat.
        room_id: String,
        /// The member.
        user_id: String,
    },
    /// Remove a member and keep them from coming back.
    BanUser {
        /// The chat.
        room_id: String,
        /// The member.
        user_id: String,
    },
    /// Give a member a role (power level).
    SetMemberRole {
        /// The chat.
        room_id: String,
        /// The member.
        user_id: String,
        /// The new role.
        role: MemberRole,
    },
    /// Hide everything from a user (`m.ignored_user_list`). Answered with
    /// [`ChatEvent::IgnoredUsers`].
    IgnoreUser {
        /// The user.
        user_id: String,
    },
    /// Show a user again.
    UnignoreUser {
        /// The user.
        user_id: String,
    },
    /// Load the list of ignored users. Answered with [`ChatEvent::IgnoredUsers`].
    LoadIgnoredUsers,
    /// Keep the composer text of a chat (empty clears it). Stored in the
    /// encrypted local store; survives restarts.
    SaveDraft {
        /// The chat.
        room_id: String,
        /// The unsent text (never logged).
        text: Text,
    },
    /// Fetch the preview card of a link through the homeserver
    /// (`/media/preview_url`). Answered with [`ChatEvent::LinkPreview`].
    FetchLinkPreview {
        /// The link (never logged).
        url: Text,
    },
    /// Search the messages of one chat. Unencrypted chats are searched on the
    /// homeserver; encrypted chats only among the messages stored on this
    /// device (the server cannot read them). Answered with
    /// [`ChatEvent::MessageSearch`].
    SearchMessages {
        /// The chat.
        room_id: String,
        /// What the user typed (never logged).
        query: Text,
    },
    /// Load older messages of the open chat until `event_id` is part of its
    /// timeline (bounded). Answered with [`ChatEvent::EventLoaded`]; the new
    /// items arrive as ordinary timeline diffs before it.
    LoadUntil {
        /// The open chat.
        room_id: String,
        /// The message to reach.
        event_id: String,
    },
}

/// Details of a group to create.
#[derive(Clone, PartialEq, Eq)]
pub struct NewGroup {
    /// The group's name.
    pub name: String,
    /// Optional description.
    pub topic: Option<String>,
    /// Optional picture file.
    pub avatar: Option<PathBuf>,
    /// End-to-end encryption (cannot be turned off later).
    pub encrypted: bool,
    /// Matrix IDs to invite.
    pub invite: Vec<String>,
}

// Manual impl: names and topics are user content.
impl fmt::Debug for NewGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewGroup")
            .field("encrypted", &self.encrypted)
            .field("avatar", &self.avatar.is_some())
            .field("invite", &self.invite.len())
            .finish_non_exhaustive()
    }
}

/// Answer or update for a [`ChatCommand`] ([`super::Event::Chat`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChatEvent {
    /// Result of [`ChatCommand::SearchUsers`].
    UserSearch {
        /// The query this answers; drop results of older queries.
        query: Text,
        /// Matching users, best first.
        users: Vec<UserRef>,
    },
    /// A direct chat or group is ready to open (it may take a moment to
    /// appear in the room list).
    ChatReady {
        /// The chat.
        room_id: String,
        /// It was created now (`false`: an existing direct chat).
        created: bool,
    },
    /// Result of [`ChatCommand::InviteUsers`] (and of the invites of a new group).
    Invited {
        /// The chat.
        room_id: String,
        /// Matrix IDs that could not be invited.
        failed: Vec<String>,
    },
    /// Result of [`ChatCommand::LoadRoomInfo`]; sent again after changes.
    RoomInfo(RoomDetails),
    /// Result of [`ChatCommand::LoadMembers`]; sent again after changes.
    Members {
        /// The chat.
        room_id: String,
        /// Joined members first, then invited ones; by role, then name.
        members: Vec<Member>,
    },
    /// The user left the chat.
    Left {
        /// The chat.
        room_id: String,
    },
    /// The users the user ignores (complete list).
    IgnoredUsers(Vec<UserRef>),
    /// Stored drafts, sent once after login.
    Drafts(Vec<Draft>),
    /// Answer to [`ChatCommand::FetchLinkPreview`]; `None` if the server has
    /// no preview for it.
    LinkPreview {
        /// The link as requested.
        url: Text,
        /// The card.
        preview: Option<LinkPreview>,
    },
    /// Result of [`ChatCommand::SearchMessages`], newest first.
    MessageSearch {
        /// The chat.
        room_id: String,
        /// The query this answers; drop results of older queries.
        query: Text,
        /// Matching messages.
        hits: Vec<SearchHit>,
        /// Only messages stored on this device were searched (encrypted chat).
        local_only: bool,
    },
    /// Result of [`ChatCommand::LoadUntil`].
    EventLoaded {
        /// The chat.
        room_id: String,
        /// The message asked for.
        event_id: String,
        /// It is part of the timeline now.
        found: bool,
    },
}

/// A message found by [`ChatCommand::SearchMessages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// Server event ID, the target of the jump.
    pub event_id: String,
    /// The sender.
    pub sender: UserRef,
    /// The user sent it.
    pub is_own: bool,
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    /// The message text (its `Debug` hides the content).
    pub body: Text,
}

/// A stored draft of a chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The chat.
    pub room_id: String,
    /// The unsent text.
    pub text: Text,
}

/// Preview card of a link.
#[derive(Clone, PartialEq, Eq)]
pub struct LinkPreview {
    /// Page title (`og:title`).
    pub title: String,
    /// Short description (`og:description`).
    pub description: String,
    /// Site name (`og:site_name`), if any.
    pub site: Option<String>,
    /// Thumbnail file in the private cache, if the page has a picture.
    pub image: Option<PathBuf>,
}

// Manual impl: previews describe pages the user's chats link to.
impl fmt::Debug for LinkPreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkPreview")
            .field("image", &self.image.is_some())
            .finish_non_exhaustive()
    }
}

/// Role of a chat member, derived from the power level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum MemberRole {
    /// Created the chat (room version 12 and later: above every power level).
    Creator,
    /// Power level 100 or more.
    Admin,
    /// Power level 50 or more.
    Moderator,
    /// Everybody else.
    User,
}

impl MemberRole {
    /// The role of a power level.
    #[must_use]
    pub fn from_level(level: i64) -> Self {
        if level >= 100 {
            Self::Admin
        } else if level >= 50 {
            Self::Moderator
        } else {
            Self::User
        }
    }

    /// The power level set for the role ([`ChatCommand::SetMemberRole`]).
    #[must_use]
    pub fn level(self) -> i64 {
        match self {
            Self::Creator | Self::Admin => 100,
            Self::Moderator => 50,
            Self::User => 0,
        }
    }
}

/// Details of a chat for the info panel.
// Flat flags bind directly to UI properties.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomDetails {
    /// The chat.
    pub room_id: String,
    /// Display name.
    pub name: String,
    /// Description, if any.
    pub topic: Option<String>,
    /// `mxc://` avatar URI.
    pub avatar_url: Option<String>,
    /// Cached avatar file, if already on disk.
    pub avatar_path: Option<PathBuf>,
    /// Messages are end-to-end encrypted.
    pub is_encrypted: bool,
    /// Direct chat with one person.
    pub is_direct: bool,
    /// The other person of a direct chat.
    pub direct_user: Option<UserRef>,
    /// Joined members.
    pub member_count: u64,
    /// The user's own role.
    pub own_role: MemberRole,
    /// The user may rename the chat.
    pub can_rename: bool,
    /// The user may change the description.
    pub can_change_topic: bool,
    /// The user may change the picture.
    pub can_change_avatar: bool,
    /// The user may invite people.
    pub can_invite: bool,
}

/// A member of a chat.
// Flat flags bind directly to UI properties.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// Who.
    pub user: UserRef,
    /// Role from the power levels.
    pub role: MemberRole,
    /// Invited, not joined yet.
    pub invited: bool,
    /// This is the user.
    pub is_own: bool,
    /// The user may remove this member.
    pub can_kick: bool,
    /// The user may ban this member.
    pub can_ban: bool,
    /// The user may change this member's role.
    pub can_change_role: bool,
}

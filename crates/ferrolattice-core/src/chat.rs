//! People and chat management: user directory, new direct chats and groups,
//! invites, chat details and members, moderation, ignored users, drafts and
//! link previews ([`ChatCommand`]).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use matrix_sdk::{
    Client, ComposerDraft, ComposerDraftType, Room, RoomMemberships, RoomState,
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{
        OwnedUserId, RoomId, UInt, UserId,
        api::client::{authenticated_media::get_media_preview, room::create_room},
        events::room::power_levels::UserPowerLevel,
        events::{
            InitialStateEvent, StateEventType,
            ignored_user_list::IgnoredUserListEventContent,
            room::{MediaSource, encryption::RoomEncryptionEventContent},
        },
        media::Method,
    },
};

use crate::{
    ChatCommand, ChatEvent, CoreError, Draft, Event, LinkPreview, Member, MemberRole, NewGroup,
    RoomDetails, Text, UserError, UserRef,
    avatars::Avatars,
    backend::{EventSink, Task},
    media,
};

/// Results of the user directory per query.
const SEARCH_LIMIT: u64 = 20;
/// Members whose avatars are fetched right away (the rest show initials).
const MEMBER_AVATARS: usize = 60;
/// Longest edge of a group picture and of link preview thumbnails.
const AVATAR_SIZE: u32 = 512;
const PREVIEW_THUMB: u32 = 240;

/// People and chat management of one session.
#[derive(Clone)]
pub(crate) struct Chat {
    client: Client,
    avatars: Avatars,
    events: EventSink,
    preview_dir: PathBuf,
    /// Link previews already fetched in this session (also misses).
    previews: Arc<Mutex<HashMap<String, Option<LinkPreview>>>>,
}

impl Chat {
    pub(crate) fn new(
        client: Client,
        avatars: Avatars,
        events: EventSink,
        preview_dir: PathBuf,
    ) -> Self {
        Self {
            client,
            avatars,
            events,
            preview_dir,
            previews: Arc::default(),
        }
    }

    /// Sends the stored drafts and keeps the ignore list up to date.
    pub(crate) fn start(&self) -> Task {
        let this = self.clone();
        Task::spawn(async move {
            let mut drafts = Vec::new();
            for room in this.client.joined_rooms() {
                if let Ok(Some(draft)) = room.load_composer_draft(None).await
                    && !draft.plain_text.trim().is_empty()
                {
                    drafts.push(Draft {
                        room_id: room.room_id().to_string(),
                        text: Text::new(draft.plain_text),
                    });
                }
            }
            this.events.emit(Event::Chat(ChatEvent::Drafts(drafts)));
            this.emit_ignored().await;
            let mut changes = this.client.subscribe_to_ignore_user_list_changes();
            while let Some(users) = changes.next().await {
                if !this.emit_users(users) {
                    break;
                }
            }
        })
    }

    /// Runs one command in the background; errors reach the UI.
    pub(crate) fn handle(&self, command: ChatCommand) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(error) = this.run(command).await {
                this.events.error(&error);
            }
        });
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) async fn run(&self, command: ChatCommand) -> Result<(), CoreError> {
        match command {
            ChatCommand::SearchUsers { query } => {
                let users = self.search(&query).await;
                let users = match users {
                    Ok(users) => users,
                    Err(error) => {
                        self.events.emit(Event::Chat(ChatEvent::UserSearch {
                            query,
                            users: Vec::new(),
                        }));
                        return Err(error);
                    }
                };
                self.events.emit(Event::Chat(ChatEvent::UserSearch {
                    query,
                    users: users.clone(),
                }));
                for user in &users {
                    self.announce(user.avatar_url.as_deref()).await;
                }
            }
            ChatCommand::StartDirectChat { user_id } => {
                let (room_id, created) = self.start_direct(&user_id).await?;
                self.events
                    .emit(Event::Chat(ChatEvent::ChatReady { room_id, created }));
            }
            ChatCommand::CreateGroup(group) => {
                let room_id = self.create_group(group).await?;
                self.events.emit(Event::Chat(ChatEvent::ChatReady {
                    room_id,
                    created: true,
                }));
            }
            ChatCommand::InviteUsers { room_id, user_ids } => {
                let room = self.room(&room_id)?;
                let mut failed = Vec::new();
                for user_id in user_ids {
                    let invited = match UserId::parse(&user_id) {
                        Ok(id) => room.invite_user_by_id(&id).await.map_err(|error| {
                            tracing::warn!(%error, "invite failed");
                        }),
                        Err(_) => Err(()),
                    };
                    if invited.is_err() {
                        failed.push(user_id);
                    }
                }
                self.events
                    .emit(Event::Chat(ChatEvent::Invited { room_id, failed }));
                self.refresh(&room).await;
            }
            ChatCommand::LoadRoomInfo { room_id } => {
                let room = self.room(&room_id)?;
                self.emit_info(&room).await;
            }
            ChatCommand::LoadMembers { room_id } => {
                let room = self.room(&room_id)?;
                self.emit_members(&room).await?;
            }
            ChatCommand::SetRoomName { room_id, name } => {
                let room = self.room(&room_id)?;
                room.set_name(name.trim().to_owned())
                    .await
                    .map_err(change_error)?;
                self.emit_info(&room).await;
            }
            ChatCommand::SetRoomTopic { room_id, topic } => {
                let room = self.room(&room_id)?;
                room.set_room_topic(topic.trim())
                    .await
                    .map_err(change_error)?;
                self.emit_info(&room).await;
            }
            ChatCommand::SetRoomAvatar { room_id, path } => {
                let room = self.room(&room_id)?;
                match path {
                    Some(path) => {
                        let (data, mime) = read_picture(path).await?;
                        room.upload_avatar(&mime, data, None)
                            .await
                            .map_err(change_error)?;
                    }
                    None => {
                        room.remove_avatar().await.map_err(change_error)?;
                    }
                }
                self.emit_info(&room).await;
            }
            ChatCommand::LeaveRoom { room_id } => {
                let room = self.room(&room_id)?;
                room.leave().await.map_err(change_error)?;
                self.events.emit(Event::Chat(ChatEvent::Left { room_id }));
            }
            ChatCommand::KickUser { room_id, user_id } => {
                let room = self.room(&room_id)?;
                let user = parse_user(&user_id)?;
                room.kick_user(&user, None).await.map_err(change_error)?;
                self.refresh(&room).await;
            }
            ChatCommand::BanUser { room_id, user_id } => {
                let room = self.room(&room_id)?;
                let user = parse_user(&user_id)?;
                room.ban_user(&user, None).await.map_err(change_error)?;
                self.refresh(&room).await;
            }
            ChatCommand::SetMemberRole {
                room_id,
                user_id,
                role,
            } => {
                let room = self.room(&room_id)?;
                let user = parse_user(&user_id)?;
                let level = matrix_sdk::ruma::Int::new_saturating(role.level());
                room.update_power_levels(vec![(&user, level)])
                    .await
                    .map_err(change_error)?;
                self.refresh(&room).await;
            }
            ChatCommand::IgnoreUser { user_id } => {
                let user = parse_user(&user_id)?;
                self.client
                    .account()
                    .ignore_user(&user)
                    .await
                    .map_err(change_error)?;
                let mut users = self.ignored().await;
                if !users.contains(&user) {
                    users.push(user);
                }
                self.emit_users(users);
            }
            ChatCommand::UnignoreUser { user_id } => {
                let user = parse_user(&user_id)?;
                self.client
                    .account()
                    .unignore_user(&user)
                    .await
                    .map_err(change_error)?;
                let mut users = self.ignored().await;
                users.retain(|id| *id != user);
                self.emit_users(users);
            }
            ChatCommand::LoadIgnoredUsers => self.emit_ignored().await,
            ChatCommand::SaveDraft { room_id, text } => {
                let room = self.room(&room_id)?;
                if text.trim().is_empty() {
                    room.clear_composer_draft(None).await?;
                } else {
                    room.save_composer_draft(
                        ComposerDraft {
                            plain_text: text.into_string(),
                            html_text: None,
                            draft_type: ComposerDraftType::NewMessage,
                            attachments: Vec::new(),
                        },
                        None,
                    )
                    .await?;
                }
            }
            ChatCommand::SearchMessages { room_id, query } => {
                let room = self.room(&room_id)?;
                let (hits, local_only) = crate::search::search(&room, &query).await?;
                for hit in &hits {
                    self.announce(hit.sender.avatar_url.as_deref()).await;
                }
                self.events.emit(Event::Chat(ChatEvent::MessageSearch {
                    room_id,
                    query,
                    hits,
                    local_only,
                }));
            }
            // Needs the open timeline: handled by the backend loop.
            ChatCommand::LoadUntil { .. } => {}
            ChatCommand::FetchLinkPreview { url } => {
                let preview = self.link_preview(url.as_str()).await;
                self.events
                    .emit(Event::Chat(ChatEvent::LinkPreview { url, preview }));
            }
        }
        Ok(())
    }

    fn room(&self, room_id: &str) -> Result<Room, CoreError> {
        let room_id = RoomId::parse(room_id).map_err(|_| UserError::RoomNotFound)?;
        Ok(self
            .client
            .get_room(&room_id)
            .ok_or(UserError::RoomNotFound)?)
    }

    fn own_id(&self) -> Result<OwnedUserId, CoreError> {
        Ok(self
            .client
            .user_id()
            .ok_or(UserError::NotLoggedIn)?
            .to_owned())
    }

    /// Emits the avatar of `url` once it is on disk.
    async fn announce(&self, url: Option<&str>) {
        if let Some(url) = url
            && let Some(path) = self.avatars.get(url).await
        {
            self.events.emit(Event::AvatarLoaded {
                mxc_uri: url.to_owned(),
                path,
            });
        }
    }

    // ---- user directory and new chats ----

    async fn search(&self, query: &Text) -> Result<Vec<UserRef>, CoreError> {
        let term = query.trim();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        let own = self.own_id()?;
        let mut users: Vec<UserRef> = Vec::new();
        // A complete Matrix ID is offered even if the directory does not know it.
        if let Ok(user_id) = UserId::parse(term)
            && user_id != own
        {
            users.push(self.profile(&user_id).await.unwrap_or_else(|| UserRef {
                user_id: user_id.to_string(),
                display_name: None,
                avatar_url: None,
            }));
        }
        let Ok(response) = self.client.search_users(term, SEARCH_LIMIT).await else {
            if users.is_empty() {
                tracing::warn!("user directory search failed");
                return Err(UserError::UserSearchFailed.into());
            }
            return Ok(users);
        };
        for user in response.results {
            if user.user_id == own || users.iter().any(|u| u.user_id == user.user_id.as_str()) {
                continue;
            }
            users.push(UserRef {
                user_id: user.user_id.to_string(),
                display_name: user.display_name.filter(|name| !name.is_empty()),
                avatar_url: user.avatar_url.map(|url| url.to_string()),
            });
        }
        Ok(users)
    }

    /// The public profile of a user; `None` if it cannot be read.
    async fn profile(&self, user_id: &UserId) -> Option<UserRef> {
        let profile = self
            .client
            .account()
            .fetch_user_profile_of(user_id)
            .await
            .ok()?;
        let text = |key: &str| {
            profile
                .get(key)
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
        };
        Some(UserRef {
            user_id: user_id.to_string(),
            display_name: text("displayname"),
            avatar_url: text("avatar_url"),
        })
    }

    /// Fails with [`UserError::UserNotFound`] if the server says the user
    /// does not exist. Other failures (profile lookups may be restricted)
    /// let the invite decide.
    async fn check_exists(&self, user_id: &UserId) -> Result<(), CoreError> {
        match self.client.account().fetch_user_profile_of(user_id).await {
            Err(error)
                if matches!(
                    error.client_api_error_kind(),
                    Some(matrix_sdk::ruma::api::error::ErrorKind::NotFound)
                ) =>
            {
                Err(UserError::UserNotFound.into())
            }
            _ => Ok(()),
        }
    }

    async fn start_direct(&self, user_id: &str) -> Result<(String, bool), CoreError> {
        let user = parse_user(user_id)?;
        if user == self.own_id()? {
            return Err(UserError::UserNotFound.into());
        }
        if let Some(room) = self.client.get_dm_room(&user) {
            return Ok((room.room_id().to_string(), false));
        }
        self.check_exists(&user).await?;
        let room = self.client.create_dm(&user).await.map_err(|error| {
            tracing::warn!(%error, "creating a direct chat failed");
            create_error(&error)
        })?;
        Ok((room.room_id().to_string(), true))
    }

    async fn create_group(&self, group: NewGroup) -> Result<String, CoreError> {
        let mut invite = Vec::new();
        for user_id in &group.invite {
            invite.push(parse_user(user_id)?);
        }
        let picture = match &group.avatar {
            Some(path) => Some(read_picture(path.clone()).await?),
            None => None,
        };
        let mut request = create_room::v3::Request::new();
        let name = group.name.trim();
        if !name.is_empty() {
            request.name = Some(name.to_owned());
        }
        request.topic = group
            .topic
            .map(|topic| topic.trim().to_owned())
            .filter(|topic| !topic.is_empty());
        request.invite = invite;
        request.preset = Some(create_room::v3::RoomPreset::PrivateChat);
        if group.encrypted {
            request.initial_state = vec![
                InitialStateEvent::with_empty_state_key(
                    RoomEncryptionEventContent::with_recommended_defaults(),
                )
                .to_raw_any(),
            ];
        }
        let room = self.client.create_room(request).await.map_err(|error| {
            tracing::warn!(%error, "creating a group failed");
            create_error(&error)
        })?;
        if let Some((data, mime)) = picture
            && let Err(error) = room.upload_avatar(&mime, data, None).await
        {
            // The group exists; only its picture is missing.
            tracing::warn!(%error, "group picture upload failed");
            self.events.emit(Event::Error(UserError::ChatChangeFailed));
        }
        Ok(room.room_id().to_string())
    }

    // ---- chat details and members ----

    /// Details and members again, after a change.
    async fn refresh(&self, room: &Room) {
        self.emit_info(room).await;
        if let Err(error) = self.emit_members(room).await {
            tracing::debug!(%error, "member list refresh failed");
        }
    }

    async fn emit_info(&self, room: &Room) {
        let Ok(own) = self.own_id() else { return };
        let levels = room.power_levels_or_default().await;
        let name = match room.cached_display_name() {
            Some(name) => name.to_string(),
            None => room
                .display_name()
                .await
                .map_or_else(|_| room.room_id().to_string(), |name| name.to_string()),
        };
        let is_direct = room.is_direct().await.unwrap_or(false);
        let mut direct_user = None;
        if is_direct
            && let Some(target) = room
                .direct_targets()
                .iter()
                .find_map(|t| t.as_user_id().map(ToOwned::to_owned))
        {
            let member = room.get_member_no_sync(&target).await.ok().flatten();
            direct_user = Some(UserRef {
                user_id: target.to_string(),
                display_name: member
                    .as_ref()
                    .and_then(|m| m.display_name().map(ToOwned::to_owned)),
                avatar_url: member
                    .as_ref()
                    .and_then(|m| m.avatar_url().map(ToString::to_string)),
            });
        }
        let avatar_url = room.avatar_url().map(|url| url.to_string());
        let avatar_path = match &avatar_url {
            Some(url) => self.avatars.get(url).await,
            None => None,
        };
        let details = RoomDetails {
            room_id: room.room_id().to_string(),
            name,
            topic: room.topic().filter(|topic| !topic.is_empty()),
            avatar_url,
            avatar_path,
            is_encrypted: room.encryption_state().is_encrypted(),
            is_direct,
            direct_user,
            member_count: room.joined_members_count(),
            own_role: role(levels.for_user(&own)),
            can_rename: levels.user_can_send_state(&own, StateEventType::RoomName),
            can_change_topic: levels.user_can_send_state(&own, StateEventType::RoomTopic),
            can_change_avatar: levels.user_can_send_state(&own, StateEventType::RoomAvatar),
            can_invite: room.state() == RoomState::Joined && levels.user_can_invite(&own),
        };
        self.events.emit(Event::Chat(ChatEvent::RoomInfo(details)));
    }

    async fn emit_members(&self, room: &Room) -> Result<(), CoreError> {
        let own = self.own_id()?;
        let levels = room.power_levels_or_default().await;
        let list = room
            .members(RoomMemberships::JOIN | RoomMemberships::INVITE)
            .await?;
        let mut members: Vec<Member> = list
            .iter()
            .map(|member| {
                let id = member.user_id();
                let is_own = id == own;
                Member {
                    user: UserRef {
                        user_id: id.to_string(),
                        display_name: member.display_name().map(ToOwned::to_owned),
                        avatar_url: member.avatar_url().map(ToString::to_string),
                    },
                    role: role(member.power_level()),
                    invited: *member.membership()
                        == matrix_sdk::ruma::events::room::member::MembershipState::Invite,
                    is_own,
                    can_kick: !is_own && levels.user_can_kick_user(&own, id),
                    can_ban: !is_own && levels.user_can_ban_user(&own, id),
                    can_change_role: !is_own && levels.user_can_change_user_power_level(&own, id),
                }
            })
            .collect();
        sort_members(&mut members);
        let urls: Vec<String> = members
            .iter()
            .filter_map(|m| m.user.avatar_url.clone())
            .take(MEMBER_AVATARS)
            .collect();
        self.events.emit(Event::Chat(ChatEvent::Members {
            room_id: room.room_id().to_string(),
            members,
        }));
        for url in urls {
            self.announce(Some(&url)).await;
        }
        Ok(())
    }

    // ---- ignored users ----

    async fn ignored(&self) -> Vec<OwnedUserId> {
        self.client
            .account()
            .account_data::<IgnoredUserListEventContent>()
            .await
            .ok()
            .flatten()
            .and_then(|raw| raw.deserialize().ok())
            .map(|content| content.ignored_users.into_keys().collect())
            .unwrap_or_default()
    }

    async fn emit_ignored(&self) {
        let users = self.ignored().await;
        self.emit_users(users);
    }

    fn emit_users(&self, mut users: Vec<OwnedUserId>) -> bool {
        users.sort();
        self.events.emit(Event::Chat(ChatEvent::IgnoredUsers(
            users
                .into_iter()
                .map(|id| UserRef {
                    user_id: id.to_string(),
                    display_name: None,
                    avatar_url: None,
                })
                .collect(),
        )))
    }

    // ---- link previews ----

    async fn link_preview(&self, url: &str) -> Option<LinkPreview> {
        if let Some(cached) = self
            .previews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(url)
        {
            return cached.clone();
        }
        let preview = self.fetch_preview(url).await;
        self.previews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(url.to_owned(), preview.clone());
        preview
    }

    async fn fetch_preview(&self, url: &str) -> Option<LinkPreview> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        let request = get_media_preview::v1::Request::new(url.to_owned());
        let Ok(response) = self.client.send(request).await else {
            tracing::debug!("link preview unavailable");
            return None;
        };
        let data: serde_json::Value = serde_json::from_str(response.data?.get()).ok()?;
        let mut preview = parse_preview(&data)?;
        if let Some(image) = data.get("og:image").and_then(serde_json::Value::as_str)
            && image.starts_with("mxc://")
        {
            preview.image = self.preview_image(image).await;
        }
        Some(preview)
    }

    /// Downloads and shrinks the picture of a preview into the private cache.
    async fn preview_image(&self, mxc: &str) -> Option<PathBuf> {
        let stem = media::file_stem(mxc);
        for extension in ["jpg", "png"] {
            let path = self.preview_dir.join(format!("{stem}.{extension}"));
            if tokio::fs::try_exists(&path).await.unwrap_or(false) {
                return Some(path);
            }
        }
        let size = UInt::from(PREVIEW_THUMB);
        let mut settings = MediaThumbnailSettings::new(size, size);
        settings.method = Method::Scale;
        let request = MediaRequestParameters {
            source: MediaSource::Plain(mxc.into()),
            format: MediaFormat::Thumbnail(settings),
        };
        let bytes = self
            .client
            .media()
            .get_media_content(&request, false)
            .await
            .ok()?;
        let shrunk =
            tokio::task::spawn_blocking(move || media::shrink_image(&bytes, PREVIEW_THUMB))
                .await
                .ok()?
                .ok()?;
        tokio::fs::create_dir_all(&self.preview_dir).await.ok()?;
        let path = self
            .preview_dir
            .join(format!("{stem}.{}", shrunk.extension));
        tokio::fs::write(&path, &shrunk.data).await.ok()?;
        Some(path)
    }
}

fn parse_user(user_id: &str) -> Result<OwnedUserId, CoreError> {
    UserId::parse(user_id.trim()).map_err(|_| CoreError::User(UserError::UserNotFound))
}

fn role(level: UserPowerLevel) -> MemberRole {
    match level {
        UserPowerLevel::Infinite => MemberRole::Creator,
        UserPowerLevel::Int(level) => MemberRole::from_level(i64::from(level)),
        _ => MemberRole::User,
    }
}

/// Joined before invited, then by role, then by name.
pub(crate) fn sort_members(members: &mut [Member]) {
    members.sort_by_cached_key(|member| {
        (
            member.invited,
            member.role,
            member
                .user
                .display_name
                .as_deref()
                .unwrap_or(&member.user.user_id)
                .trim_start_matches('@')
                .to_lowercase(),
        )
    });
}

/// A refused change is a permission problem; anything else failed.
fn change_error(error: matrix_sdk::Error) -> CoreError {
    tracing::warn!(%error, "chat change failed");
    match CoreError::from(error).user_error() {
        UserError::InvalidCredentials | UserError::Forbidden => UserError::Forbidden.into(),
        UserError::ServerUnreachable => UserError::ServerUnreachable.into(),
        UserError::RateLimited => UserError::RateLimited.into(),
        _ => UserError::ChatChangeFailed.into(),
    }
}

fn create_error(error: &matrix_sdk::Error) -> CoreError {
    if matches!(
        error.client_api_error_kind(),
        Some(matrix_sdk::ruma::api::error::ErrorKind::NotFound)
    ) {
        UserError::UserNotFound.into()
    } else {
        UserError::ChatCreateFailed.into()
    }
}

/// Reads a picture file and shrinks it for use as a chat picture.
async fn read_picture(path: PathBuf) -> Result<(Vec<u8>, mime::Mime), CoreError> {
    tokio::task::spawn_blocking(move || picture_from(&path))
        .await
        .map_err(|_| UserError::FileUnreadable)?
}

fn picture_from(path: &Path) -> Result<(Vec<u8>, mime::Mime), CoreError> {
    let meta = std::fs::metadata(path).map_err(|_| UserError::FileUnreadable)?;
    if !meta.is_file() || meta.len() > media::MAX_UPLOAD_BYTES {
        return Err(UserError::FileUnreadable.into());
    }
    let bytes = std::fs::read(path).map_err(|_| UserError::FileUnreadable)?;
    let shrunk = media::shrink_image(&bytes, AVATAR_SIZE).map_err(|_| UserError::FileUnreadable)?;
    let mime = if shrunk.extension == "png" {
        mime::IMAGE_PNG
    } else {
        mime::IMAGE_JPEG
    };
    Ok((shrunk.data, mime))
}

/// The card fields of a `preview_url` answer; `None` without a title.
pub(crate) fn parse_preview(data: &serde_json::Value) -> Option<LinkPreview> {
    let text = |key: &str| {
        data.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| text.chars().take(300).collect::<String>())
    };
    let title = text("og:title")?;
    Some(LinkPreview {
        title,
        description: text("og:description").unwrap_or_default(),
        site: text("og:site_name"),
        image: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_needs_a_title() {
        let data = serde_json::json!({"og:description": "only text"});
        assert!(parse_preview(&data).is_none());
        let data = serde_json::json!({
            "og:title": " Example ",
            "og:description": "A page",
            "og:site_name": "",
        });
        let preview = parse_preview(&data);
        assert_eq!(preview.as_ref().map(|p| p.title.as_str()), Some("Example"));
        assert_eq!(
            preview.as_ref().map(|p| p.description.as_str()),
            Some("A page")
        );
        assert!(preview.is_some_and(|p| p.site.is_none()));
    }

    #[test]
    fn roles_follow_power_levels() {
        assert_eq!(
            role(UserPowerLevel::Int(matrix_sdk::ruma::Int::from(100))),
            MemberRole::Admin
        );
        assert_eq!(
            role(UserPowerLevel::Int(matrix_sdk::ruma::Int::from(50))),
            MemberRole::Moderator
        );
        assert_eq!(
            role(UserPowerLevel::Int(matrix_sdk::ruma::Int::from(0))),
            MemberRole::User
        );
        assert_eq!(role(UserPowerLevel::Infinite), MemberRole::Creator);
        assert_eq!(MemberRole::Moderator.level(), 50);
    }

    #[test]
    fn members_sort_joined_then_role_then_name() {
        let member = |name: &str, role, invited| Member {
            user: UserRef {
                user_id: format!("@{}:x", name.to_lowercase()),
                display_name: Some(name.to_owned()),
                avatar_url: None,
            },
            role,
            invited,
            is_own: false,
            can_kick: false,
            can_ban: false,
            can_change_role: false,
        };
        let mut members = vec![
            member("Zoe", MemberRole::User, false),
            member("Ann", MemberRole::User, true),
            member("Bob", MemberRole::Admin, false),
            member("Amy", MemberRole::User, false),
        ];
        sort_members(&mut members);
        let names: Vec<_> = members
            .iter()
            .filter_map(|m| m.user.display_name.as_deref())
            .collect();
        assert_eq!(names, ["Bob", "Amy", "Zoe", "Ann"]);
    }
}

//! Integration tests against a real homeserver (`docker/compose.yml`).
//!
//! Opt-in: every test is `#[ignore]`d, so `cargo test --workspace` needs no
//! Docker. Run them with
//!
//! ```sh
//! docker compose -f docker/compose.yml up -d
//! FERROLATTICE_TEST_HOMESERVER=http://localhost:6167 \
//!   cargo test -p ferrolattice-core --test integration -- --ignored --test-threads=1
//! ```
//!
//! The backend under test uses a temp directory and in-memory secrets; a
//! second user is driven directly through `matrix-sdk`.

use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ferrolattice_core::{
    BackendConfig, BackendHandle, ChatCommand, ChatEvent, Command, CoreError, Event, EventReceiver,
    ListDiff, MediaKind, MediaPurpose, MessageContent, MessageItem, NewGroup, PaginationState,
    RoomSummary, Secret, SendState, SessionState, SpaceChild, SpaceSummary, SyncMode, SyncState,
    Text, ThreadEntry, TimelineItem, TimelineItemKind, spawn_with,
};
use matrix_sdk::{
    Client,
    media::{MediaFormat, MediaRequestParameters},
    ruma::{
        EventEncryptionAlgorithm, OwnedRoomId,
        api::client::{account::register, room::create_room, uiaa},
        events::room::{
            MediaSource, encryption::RoomEncryptionEventContent, message::RoomMessageEventContent,
        },
    },
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PASSWORD: &str = "correct horse battery staple";
const REGISTRATION_TOKEN: &str = "ferrolattice-test";
const WAIT: Duration = Duration::from_secs(30);

fn homeserver() -> String {
    std::env::var("FERROLATTICE_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://localhost:6167".to_owned())
}

/// A unique user name per test run, so a long-running server can be reused.
fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{prefix}{nanos}")
}

/// Waits until the homeserver answers (the container may still be starting).
async fn wait_for_server() -> TestResult {
    let url = format!("{}/_matrix/client/versions", homeserver());
    for _ in 0..60 {
        let client = Client::builder()
            .homeserver_url(homeserver())
            .build()
            .await?;
        if client.fetch_server_versions(None).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(format!("homeserver not reachable at {url}").into())
}

/// Registers `username` and returns a logged-in SDK client (in-memory store).
async fn register(username: &str) -> Result<Client, Box<dyn std::error::Error>> {
    let client = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await?;
    let mut request = register::v3::Request::new();
    request.username = Some(username.to_owned());
    request.password = Some(PASSWORD.to_owned());
    request.initial_device_display_name = Some("integration test".to_owned());
    match client.matrix_auth().register(request.clone()).await {
        Ok(_) => {}
        Err(error) => {
            // Registration needs the static token from `docker/compose.yml`.
            let session = error
                .as_uiaa_response()
                .ok_or_else(|| format!("registration failed: {error}"))?
                .session
                .clone();
            let mut token = uiaa::RegistrationToken::new(REGISTRATION_TOKEN.to_owned());
            token.session = session;
            request.auth = Some(uiaa::AuthData::RegistrationToken(token));
            client.matrix_auth().register(request).await?;
        }
    }
    Ok(client)
}

/// The backend plus the state rebuilt from its events.
struct App {
    handle: Option<BackendHandle>,
    events: EventReceiver,
    rooms: Vec<RoomSummary>,
    timeline: Vec<TimelineItem>,
    typing: Vec<String>,
}

impl App {
    fn start(config: BackendConfig) -> Result<Self, CoreError> {
        let (handle, events) = spawn_with(config)?;
        Ok(Self {
            handle: Some(handle),
            events,
            rooms: Vec::new(),
            timeline: Vec::new(),
            typing: Vec::new(),
        })
    }

    fn send(&self, command: Command) -> Result<(), CoreError> {
        self.handle
            .as_ref()
            .ok_or(CoreError::BackendStopped)?
            .send(command)
    }

    /// Applies events until `done` returns `true`; fails on timeout or on
    /// an `Event::Error` (unless `done` accepts it).
    async fn until(
        &mut self,
        what: &str,
        mut done: impl FnMut(&Self, &Event) -> bool,
    ) -> Result<Event, Box<dyn std::error::Error>> {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let event = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .map_err(|_| format!("timed out waiting for {what}"))?
                .ok_or_else(|| format!("backend stopped while waiting for {what}"))?;
            match &event {
                Event::RoomList(diffs) => {
                    for diff in diffs.clone() {
                        diff.apply(&mut self.rooms);
                    }
                }
                Event::Timeline { diffs, .. } => {
                    for diff in diffs.clone() {
                        diff.apply(&mut self.timeline);
                    }
                }
                Event::Typing { users, .. } => {
                    self.typing = users.iter().map(|u| u.user_id.clone()).collect();
                }
                _ => {}
            }
            if done(self, &event) {
                return Ok(event);
            }
            if let Event::Error(error) = event {
                return Err(format!("unexpected error {error:?} while waiting for {what}").into());
            }
        }
    }

    fn room(&self, room_id: &OwnedRoomId) -> Option<&RoomSummary> {
        self.rooms.iter().find(|r| r.room_id == room_id.as_str())
    }

    fn texts(&self) -> Vec<(String, SendState)> {
        self.timeline
            .iter()
            .filter_map(|item| match &item.kind {
                TimelineItemKind::Message(message) => match &message.content {
                    MessageContent::Text { body, .. } => {
                        Some((body.as_str().to_owned(), message.send_state))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    async fn login(&mut self, username: &str) -> TestResult {
        self.until("logged out", |_, e| {
            *e == Event::Session(SessionState::LoggedOut)
        })
        .await?;
        self.send(Command::LoginPassword {
            server: homeserver(),
            username: username.to_owned(),
            password: Secret::new(PASSWORD),
        })?;
        self.logged_in().await
    }

    async fn logged_in(&mut self) -> TestResult {
        self.until("login", |_, e| {
            matches!(e, Event::Session(SessionState::LoggedIn(_)))
        })
        .await?;
        self.until("sync", |_, e| {
            matches!(e, Event::Sync(SyncState::Running(SyncMode::SlidingSync)))
        })
        .await?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CoreError> {
        self.handle.take().map_or(Ok(()), BackendHandle::shutdown)
    }
}

fn config(dir: &Path) -> BackendConfig {
    BackendConfig::in_dir(dir)
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn check_homeserver_reports_login_methods() -> TestResult {
    wait_for_server().await?;
    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.send(Command::CheckHomeserver {
        server: homeserver(),
    })?;
    let event = app
        .until("homeserver info", |_, e| {
            matches!(e, Event::HomeserverChecked(_))
        })
        .await?;
    let Event::HomeserverChecked(info) = event else {
        return Err("wrong event".into());
    };
    assert!(info.supports_password);
    println!(
        "sliding sync: {}, oauth: {}, sso: {}",
        info.supports_sliding_sync, info.supports_oauth, info.supports_sso
    );
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn wrong_password_is_rejected_and_cleaned_up() -> TestResult {
    wait_for_server().await?;
    let username = unique("wrongpw");
    register(&username).await?;
    let dir = tempfile::tempdir()?;
    let config = config(dir.path());
    let mut app = App::start(config.clone())?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.send(Command::LoginPassword {
        server: homeserver(),
        username,
        password: Secret::new("wrong"),
    })?;
    app.until("rejection", |_, e| {
        *e == Event::Error(ferrolattice_core::UserError::InvalidCredentials)
    })
    .await?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    let stores = std::fs::read_dir(config.data_dir.join("stores")).map_or(0, Iterator::count);
    assert_eq!(stores, 0, "failed login must not leave a store behind");
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn login_restore_and_logout() -> TestResult {
    wait_for_server().await?;
    let username = unique("restore");
    register(&username).await?;
    let dir = tempfile::tempdir()?;
    // Clones share the in-memory secrets, like the keyring across restarts.
    let config = config(dir.path());

    let mut app = App::start(config.clone())?;
    app.login(&username).await?;
    assert!(config.data_dir.join("session.json").exists());
    app.stop()?;

    let mut app = App::start(config.clone())?;
    app.until("restoring", |_, e| {
        *e == Event::Session(SessionState::Restoring)
    })
    .await?;
    app.logged_in().await?;

    app.send(Command::Logout)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    assert!(!config.data_dir.join("session.json").exists());
    let stores = std::fs::read_dir(config.data_dir.join("stores")).map_or(0, Iterator::count);
    assert_eq!(stores, 0);
    app.stop()?;

    // The next start has nothing to restore.
    let mut app = App::start(config)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn invite_timeline_send_receipts_and_typing() -> TestResult {
    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&bob_name).await?;

    // Alice creates a room and invites Bob: it shows up as invite.
    let mut request = create_room::v3::Request::new();
    request.name = Some("Integration".to_owned());
    let room = alice.create_room(request).await?;
    let room_id = room.room_id().to_owned();
    room.invite_user_by_id(&bob_id).await?;
    app.until("invite in room list", |app, _| {
        app.room(&room_id).is_some_and(|r| r.is_invite)
    })
    .await?;

    app.send(Command::AcceptInvite {
        room_id: room_id.to_string(),
    })?;
    app.until("joined room", |app, _| {
        app.room(&room_id).is_some_and(|r| !r.is_invite)
    })
    .await?;

    // Alice writes; Bob's room list and timeline show it.
    alice
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await?;
    let room = alice.get_room(&room_id).ok_or("alice lost the room")?;
    room.send(RoomMessageEventContent::text_plain("hello bob"))
        .await?;
    app.until("unread message in room list", |app, _| {
        app.room(&room_id).is_some_and(|r| {
            r.last_message.as_ref().is_some_and(|m| {
                matches!(&m.content, MessageContent::Text { body, .. } if body.as_str() == "hello bob")
            })
        })
    })
    .await?;

    app.send(Command::OpenRoom {
        room_id: room_id.to_string(),
    })?;
    app.until("message in timeline", |app, _| {
        app.texts().iter().any(|(text, _)| text == "hello bob")
    })
    .await?;

    // Bob answers with Markdown: local echo first, then sent.
    app.send(Command::SendText {
        room_id: room_id.to_string(),
        body: Text::new("**hi** alice"),
    })?;
    app.until("local echo", |app, _| {
        app.texts().iter().any(|(text, _)| text == "**hi** alice")
    })
    .await?;
    app.until("sent", |app, _| {
        app.texts()
            .iter()
            .any(|(text, state)| text == "**hi** alice" && *state == SendState::Sent)
    })
    .await?;
    let has_html = app.timeline.iter().any(|item| {
        matches!(&item.kind, TimelineItemKind::Message(m)
            if matches!(&m.content, MessageContent::Text { html: Some(html), .. } if html.contains("<strong>hi</strong>")))
    });
    assert!(has_html, "markdown must be sent as HTML");

    app.send(Command::MarkAsRead {
        room_id: room_id.to_string(),
    })?;
    app.until("unread cleared", |app, _| {
        app.room(&room_id).is_some_and(|r| r.unread_messages == 0)
    })
    .await?;

    // Typing: Alice types, Bob sees it; Bob's own typing reaches the server.
    room.typing_notice(true).await?;
    let alice_id = alice.user_id().ok_or("no alice id")?.to_string();
    app.until("typing", |app, _| app.typing.contains(&alice_id))
        .await?;
    app.send(Command::SetTyping {
        room_id: room_id.to_string(),
        typing: true,
    })?;

    // Back-pagination reaches the room start.
    app.send(Command::PaginateBackwards {
        room_id: room_id.to_string(),
        count: 50,
    })?;
    app.until("timeline start", |app, _| {
        app.timeline
            .iter()
            .any(|item| item.kind == TimelineItemKind::TimelineStart)
    })
    .await?;

    app.send(Command::CloseRoom)?;
    app.send(Command::Logout)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

impl App {
    fn message(&self, pred: impl Fn(&MessageItem) -> bool) -> Option<(&str, &MessageItem)> {
        self.timeline.iter().find_map(|item| match &item.kind {
            TimelineItemKind::Message(m) if pred(m) => Some((item.id.as_str(), m)),
            _ => None,
        })
    }

    fn text_item(&self, text: &str) -> Option<(&str, &MessageItem)> {
        self.message(
            |m| matches!(&m.content, MessageContent::Text { body, .. } if body.as_str() == text),
        )
    }
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
#[allow(clippy::too_many_lines)]
async fn media_reactions_replies_edits_and_redaction() -> TestResult {
    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&bob_name).await?;
    let room = alice.create_room(create_room::v3::Request::new()).await?;
    let room_id = room.room_id().to_owned();
    room.invite_user_by_id(&bob_id).await?;
    app.until("invite", |app, _| {
        app.room(&room_id).is_some_and(|r| r.is_invite)
    })
    .await?;
    app.send(Command::AcceptInvite {
        room_id: room_id.to_string(),
    })?;
    app.until("joined", |app, _| {
        app.room(&room_id).is_some_and(|r| !r.is_invite)
    })
    .await?;
    app.send(Command::OpenRoom {
        room_id: room_id.to_string(),
    })?;
    alice
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await?;
    let room = alice.get_room(&room_id).ok_or("alice lost the room")?;
    let rid = room_id.to_string();

    // Bob sends a picture with a caption.
    let picture = dir.path().join("picture.png");
    image::RgbaImage::from_pixel(64, 48, image::Rgba([200, 30, 30, 255])).save(&picture)?;
    app.send(Command::SendMedia {
        room_id: rid.clone(),
        path: picture,
        caption: Some(Text::new("a red picture")),
        reply_to: None,
    })?;
    app.until("image sent", |app, _| {
        app.message(|m| {
            m.send_state == SendState::Sent
                && matches!(&m.content, MessageContent::Media { info, .. }
                    if info.kind == MediaKind::Image
                        && info.width == Some(64)
                        && info.height == Some(48)
                        && info.caption.as_ref().is_some_and(|c| c.as_str() == "a red picture"))
        })
        .is_some()
    })
    .await?;

    // Alice sends a picture; it arrives (encrypted rooms are not used here).
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 255, 255]))
        .write_to(&mut png, image::ImageFormat::Png)?;
    room.send_attachment(
        "blue.png",
        &mime::IMAGE_PNG,
        png.into_inner(),
        matrix_sdk::attachment::AttachmentConfig::new(),
    )
    .await?;
    app.until("image received", |app, _| {
        app.message(|m| {
            !m.is_own
                && matches!(&m.content, MessageContent::Media { info, .. }
                    if info.kind == MediaKind::Image && info.file_name == "blue.png")
        })
        .is_some()
    })
    .await?;

    // Text, reaction on and off.
    app.send(Command::SendText {
        room_id: rid.clone(),
        body: Text::new("base"),
    })?;
    app.until("base sent", |app, _| {
        app.text_item("base")
            .is_some_and(|(_, m)| m.send_state == SendState::Sent)
    })
    .await?;
    let base = app
        .text_item("base")
        .map(|(id, _)| id.to_owned())
        .ok_or("no base")?;
    app.send(Command::ToggleReaction {
        room_id: rid.clone(),
        item_id: base.clone(),
        key: "\u{1F44D}".to_owned(),
    })?;
    app.until("reaction", |app, _| {
        app.text_item("base").is_some_and(|(_, m)| {
            m.reactions
                .iter()
                .any(|r| r.key == "\u{1F44D}" && r.count == 1 && r.own)
        })
    })
    .await?;
    app.send(Command::ToggleReaction {
        room_id: rid.clone(),
        item_id: base.clone(),
        key: "\u{1F44D}".to_owned(),
    })?;
    app.until("reaction removed", |app, _| {
        app.text_item("base")
            .is_some_and(|(_, m)| m.reactions.is_empty())
    })
    .await?;

    // Reply, edit and redaction.
    app.send(Command::SendReply {
        room_id: rid.clone(),
        item_id: base.clone(),
        body: Text::new("answer"),
    })?;
    app.until("reply", |app, _| {
        app.text_item("answer")
            .is_some_and(|(_, m)| m.reply_to.is_some() && m.send_state == SendState::Sent)
    })
    .await?;
    app.send(Command::EditMessage {
        room_id: rid.clone(),
        item_id: base.clone(),
        body: Text::new("base, edited"),
    })?;
    app.until("edit", |app, _| {
        app.text_item("base, edited").is_some_and(|(_, m)| m.edited)
    })
    .await?;
    let answer = app
        .text_item("answer")
        .map(|(id, _)| id.to_owned())
        .ok_or("no answer")?;
    app.send(Command::Redact {
        room_id: rid.clone(),
        item_id: answer,
    })?;
    app.until("redaction", |app, _| {
        app.text_item("answer").is_none()
            && app
                .message(|m| m.content == MessageContent::Redacted)
                .is_some()
    })
    .await?;

    app.send(Command::CloseRoom)?;
    app.send(Command::Logout)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn encrypted_attachment_round_trip() -> TestResult {
    wait_for_server().await?;
    let name = unique("media");
    let client = register(&name).await?;
    let room = client.create_room(create_room::v3::Request::new()).await?;
    room.send_state_event(RoomEncryptionEventContent::new(
        EventEncryptionAlgorithm::MegolmV1AesSha2,
    ))
    .await?;
    let room_id = room.room_id().to_string();

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&name).await?;
    app.until("encrypted room", |app, _| {
        app.rooms.iter().any(|room| room.room_id == room_id)
    })
    .await?;
    app.send(Command::OpenRoom {
        room_id: room_id.clone(),
    })?;
    app.until(
        "open encrypted timeline",
        |_, event| matches!(event, Event::Timeline { room_id: id, .. } if *id == room_id),
    )
    .await?;

    let body = b"encrypted attachment test";
    let path = dir.path().join("attachment.txt");
    std::fs::write(&path, body)?;
    app.send(Command::SendMedia {
        room_id: room_id.clone(),
        path,
        caption: None,
        reply_to: None,
    })?;
    let sent_file = |item: &TimelineItem| match &item.kind {
        TimelineItemKind::Message(message) if message.send_state == SendState::Sent => {
            matches!(&message.content, MessageContent::Media { info, .. }
                if info.kind == MediaKind::File && info.file_name == "attachment.txt"
                    && info.source.starts_with("mxc://") && !info.source.contains("send-queue.local"))
        }
        _ => false,
    };
    app.until("encrypted attachment sent", |app, _| {
        app.timeline.iter().any(sent_file)
    })
    .await?;
    let item = app
        .timeline
        .iter()
        .find(|item| sent_file(item))
        .ok_or("missing attachment")?;
    let TimelineItemKind::Message(message) = &item.kind else {
        return Err("missing message contents".into());
    };
    let MessageContent::Media { info, .. } = &message.content else {
        return Err("missing media contents".into());
    };
    let wire = client
        .media()
        .get_media_content(
            &MediaRequestParameters {
                source: MediaSource::Plain(info.source.as_str().into()),
                format: MediaFormat::File,
            },
            false,
        )
        .await?;
    assert_eq!(wire.len(), body.len());
    assert_ne!(wire, body, "the server should store ciphertext");

    let saved = dir.path().join("saved.txt");
    app.send(Command::FetchMedia {
        room_id,
        item_id: item.id.clone(),
        purpose: MediaPurpose::SaveTo(saved.clone()),
    })?;
    app.until(
        "decrypted file saved",
        |_, event| matches!(event, Event::MediaFetched { path: Some(path), .. } if *path == saved),
    )
    .await?;
    assert_eq!(std::fs::read(saved)?, body);
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn decline_invite_removes_room() -> TestResult {
    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&bob_name).await?;

    let room = alice.create_room(create_room::v3::Request::new()).await?;
    let room_id = room.room_id().to_owned();
    room.invite_user_by_id(&bob_id).await?;
    app.until("invite", |app, _| {
        app.room(&room_id).is_some_and(|r| r.is_invite)
    })
    .await?;
    app.send(Command::DeclineInvite {
        room_id: room_id.to_string(),
    })?;
    app.until("room gone", |app, _| app.room(&room_id).is_none())
        .await?;

    app.send(Command::RemoveSession)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn leave_room_removes_joined_room() -> TestResult {
    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&bob_name).await?;

    let room = alice.create_room(create_room::v3::Request::new()).await?;
    let room_id = room.room_id().to_owned();
    room.invite_user_by_id(&bob_id).await?;
    app.until("invite", |app, _| {
        app.room(&room_id).is_some_and(|r| r.is_invite)
    })
    .await?;
    app.send(Command::AcceptInvite {
        room_id: room_id.to_string(),
    })?;
    app.until("joined", |app, _| {
        app.room(&room_id).is_some_and(|r| !r.is_invite)
    })
    .await?;
    app.send(Command::LeaveRoom {
        room_id: room_id.to_string(),
    })?;
    app.until("room gone", |app, _| app.room(&room_id).is_none())
        .await?;

    app.send(Command::RemoveSession)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn chat_list_account_data_and_read_receipts() -> TestResult {
    use matrix_sdk::ruma::events::tag::{TagInfo, TagName};

    wait_for_server().await?;
    let username = unique("chatlist");
    let other_session = register(&username).await?;
    let room = other_session
        .create_room(create_room::v3::Request::new())
        .await?;
    let room_id = room.room_id().to_owned();

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&username).await?;
    app.until("joined room", |app, _| app.room(&room_id).is_some())
        .await?;

    app.send(Command::SetPinned {
        room_id: room_id.to_string(),
        pinned: true,
    })?;
    app.until("pinned", |app, _| {
        app.room(&room_id).is_some_and(|r| r.is_pinned)
    })
    .await?;
    app.send(Command::SetArchived {
        room_id: room_id.to_string(),
        archived: true,
    })?;
    app.until("the archive tag and favourite coexist", |app, _| {
        app.room(&room_id)
            .is_some_and(|r| r.is_pinned && r.is_archived)
    })
    .await?;

    room.remove_tag(TagName::from("u.ferrolattice.archived"))
        .await?;
    app.until("archive removed from another client", |app, _| {
        app.room(&room_id)
            .is_some_and(|r| r.is_pinned && !r.is_archived)
    })
    .await?;
    room.set_tag(TagName::from("u.ferrolattice.archived"), TagInfo::default())
        .await?;
    app.until("archive restored from another client", |app, _| {
        app.room(&room_id).is_some_and(|r| r.is_archived)
    })
    .await?;

    app.send(Command::SetUnread {
        room_id: room_id.to_string(),
        unread: true,
    })?;
    app.until("marked unread without opening a timeline", |app, _| {
        app.room(&room_id).is_some_and(|r| r.marked_unread)
    })
    .await?;
    app.send(Command::MarkAsRead {
        room_id: room_id.to_string(),
    })?;
    app.until("marked read without opening a timeline", |app, _| {
        app.room(&room_id).is_some_and(|r| !r.marked_unread)
    })
    .await?;
    assert_eq!(app.timeline.len(), 0);

    app.send(Command::RemoveSession)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
#[allow(clippy::too_many_lines)]
async fn room_order_echo_identity_pagination_and_restore() -> TestResult {
    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    // Three rooms, Bob invited to each; Bob's app joins them.
    let mut rooms = Vec::new();
    for name in ["one", "two", "three"] {
        let mut request = create_room::v3::Request::new();
        request.name = Some(name.to_owned());
        let room = alice.create_room(request).await?;
        room.invite_user_by_id(&bob_id).await?;
        rooms.push(room);
    }
    let dir = tempfile::tempdir()?;
    let config = config(dir.path());
    let mut app = App::start(config.clone())?;
    app.login(&bob_name).await?;
    for room in &rooms {
        let id = room.room_id().to_owned();
        app.until("invite", |app, _| {
            app.room(&id).is_some_and(|r| r.is_invite)
        })
        .await?;
        app.send(Command::AcceptInvite {
            room_id: id.to_string(),
        })?;
        app.until("joined", |app, _| {
            app.room(&id).is_some_and(|r| !r.is_invite)
        })
        .await?;
    }

    // Activity order: the room that got the newest message comes first.
    for (index, text) in [(0, "a"), (2, "b"), (1, "c")] {
        rooms[index]
            .send(RoomMessageEventContent::text_plain(text))
            .await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let ids: Vec<String> = rooms.iter().map(|r| r.room_id().to_string()).collect();
    app.until("rooms ordered by activity", |app, _| {
        let pos = |i: usize| app.rooms.iter().position(|r| r.room_id == ids[i]);
        matches!((pos(0), pos(1), pos(2)), (Some(a), Some(b), Some(c)) if b < c && c < a)
            && app
                .rooms
                .iter()
                .all(|r| !ids.contains(&r.room_id) || r.last_message.is_some())
    })
    .await?;
    rooms[0]
        .send(RoomMessageEventContent::text_plain("d"))
        .await?;
    app.until("room one moved to the top", |app, _| {
        let pos = |i: usize| app.rooms.iter().position(|r| r.room_id == ids[i]);
        matches!((pos(0), pos(1), pos(2)), (Some(a), Some(b), Some(c)) if a < b && b < c)
    })
    .await?;

    // A long history in room "three" for pagination.
    for n in 0..80 {
        rooms[2]
            .send(RoomMessageEventContent::text_plain(format!("history {n}")))
            .await?;
    }
    let history = rooms[2].room_id().to_string();
    app.send(Command::OpenRoom {
        room_id: history.clone(),
    })?;
    app.until("newest history message", |app, _| {
        app.texts().iter().any(|(t, _)| t == "history 79")
    })
    .await?;
    let initial = app.texts().len();
    app.send(Command::PaginateBackwards {
        room_id: history.clone(),
        count: 20,
    })?;
    app.until("older messages loaded", |app, _| {
        app.texts().len() > initial
    })
    .await?;
    let mut reached_start = false;
    for _ in 0..5 {
        app.send(Command::PaginateBackwards {
            room_id: history.clone(),
            count: 50,
        })?;
        let event = app
            .until("pagination", |_, e| {
                matches!(
                    e,
                    Event::Pagination {
                        state: PaginationState::ReachedStart,
                        ..
                    }
                )
            })
            .await;
        if event.is_ok() {
            reached_start = true;
            break;
        }
    }
    assert!(reached_start, "pagination never reached the room start");
    let texts = app.texts();
    for n in 0..80 {
        let wanted = format!("history {n}");
        assert!(texts.iter().any(|(t, _)| *t == wanted), "{wanted} missing");
    }
    // Items are in chronological order.
    let positions: Vec<usize> = (0..80)
        .filter_map(|n| {
            let wanted = format!("history {n}");
            texts.iter().position(|(t, _)| *t == wanted)
        })
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]));

    // Local echo keeps its ID when the remote echo arrives.
    app.send(Command::SendText {
        room_id: history.clone(),
        body: Text::new("echo check"),
    })?;
    app.until("local echo", |app, _| {
        app.texts()
            .iter()
            .any(|(t, s)| t == "echo check" && *s == SendState::Sending)
    })
    .await?;
    let echo_id = app
        .timeline
        .iter()
        .find(|item| matches!(&item.kind, TimelineItemKind::Message(m)
            if matches!(&m.content, MessageContent::Text { body, .. } if body.as_str() == "echo check")))
        .map(|item| item.id.clone())
        .ok_or("echo item missing")?;
    app.until("remote echo", |app, _| {
        app.texts()
            .iter()
            .any(|(t, s)| t == "echo check" && *s == SendState::Sent)
    })
    .await?;
    let sent_id = app
        .timeline
        .iter()
        .find(|item| matches!(&item.kind, TimelineItemKind::Message(m)
            if matches!(&m.content, MessageContent::Text { body, .. } if body.as_str() == "echo check")))
        .map(|item| item.id.clone())
        .ok_or("sent item missing")?;
    assert_eq!(echo_id, sent_id, "item ID must survive the remote echo");
    assert_eq!(
        app.texts()
            .iter()
            .filter(|(t, _)| t == "echo check")
            .count(),
        1,
        "no duplicate after the remote echo"
    );

    // Restart: the session and the room list come back from disk.
    app.send(Command::CloseRoom)?;
    app.stop()?;
    let mut app = App::start(config)?;
    app.until("restoring", |_, e| {
        *e == Event::Session(SessionState::Restoring)
    })
    .await?;
    app.logged_in().await?;
    app.until("room list after restart", |app, _| {
        ids.iter()
            .all(|id| app.rooms.iter().any(|r| &r.room_id == id))
    })
    .await?;
    app.send(Command::OpenRoom { room_id: history })?;
    app.until("history after restart", |app, _| {
        app.texts().iter().any(|(t, _)| t == "echo check")
    })
    .await?;
    app.send(Command::RemoveSession)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

/// Keeps `ListDiff` in the public API surface used by the UI honest.
/// Creates a space (or a plain room) for Alice; spaces get the `m.space` type.
async fn create(
    client: &Client,
    name: &str,
    space: bool,
    public: bool,
) -> Result<matrix_sdk::Room, Box<dyn std::error::Error>> {
    use matrix_sdk::ruma::{
        api::client::room::create_room::v3::CreationContent, room::RoomType, serde::Raw,
    };
    let mut request = create_room::v3::Request::new();
    request.name = Some(name.to_owned());
    if public {
        request.preset = Some(create_room::v3::RoomPreset::PublicChat);
    }
    if space {
        let mut content = CreationContent::new();
        content.room_type = Some(RoomType::Space);
        request.creation_content = Some(Raw::new(&content)?);
    }
    Ok(client.create_room(request).await?)
}

async fn add_child(
    parent: &matrix_sdk::Room,
    child: &matrix_sdk::Room,
) -> Result<(), Box<dyn std::error::Error>> {
    use matrix_sdk::ruma::events::space::child::SpaceChildEventContent;
    let server = parent
        .client()
        .user_id()
        .ok_or("not logged in")?
        .server_name()
        .to_owned();
    parent
        .send_state_event_for_key(child.room_id(), SpaceChildEventContent::new(vec![server]))
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
#[allow(clippy::too_many_lines)]
async fn spaces_hierarchy_filter_join_and_threads() -> TestResult {
    use matrix_sdk::ruma::events::relation::Thread;
    use matrix_sdk::ruma::events::room::message::Relation;
    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    // Space "outer" contains the room "chat" and the sub-space "inner" with
    // the room "deep". The public room "extra" is in "outer" but Bob has not
    // joined it.
    let outer = create(&alice, "Outer", true, true).await?;
    let inner = create(&alice, "Inner", true, true).await?;
    let chat = create(&alice, "Chat", false, false).await?;
    let deep = create(&alice, "Deep", false, false).await?;
    let extra = create(&alice, "Extra", false, true).await?;
    add_child(&outer, &chat).await?;
    add_child(&outer, &inner).await?;
    add_child(&outer, &extra).await?;
    add_child(&inner, &deep).await?;
    let rooms_to_accept = [&chat, &deep];
    for room in rooms_to_accept {
        room.invite_user_by_id(&bob_id).await?;
    }

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&bob_name).await?;
    for room in rooms_to_accept {
        let id = room.room_id().to_owned();
        app.until("invite", |app, _| {
            app.room(&id).is_some_and(|r| r.is_invite)
        })
        .await?;
        app.send(Command::AcceptInvite {
            room_id: id.to_string(),
        })?;
        app.until("joined", |app, _| {
            app.room(&id).is_some_and(|r| !r.is_invite)
        })
        .await?;
    }
    // The (public) spaces are joined through the space command; joined
    // spaces are not part of the room list.
    for space in [&outer, &inner] {
        let id = space.room_id().to_string();
        app.send(Command::JoinSpaceRoom {
            room_id: id.clone(),
            via: vec![alice.user_id().ok_or("no id")?.server_name().to_string()],
        })?;
        app.until(
            "space joined",
            |_, event| matches!(event, Event::SpaceRoomJoined { room_id } if *room_id == id),
        )
        .await?;
    }

    // The tree: Outer > Inner, rooms collected below each space.
    let (outer_id, inner_id) = (outer.room_id().to_string(), inner.room_id().to_string());
    let (chat_id, deep_id) = (chat.room_id().to_string(), deep.room_id().to_string());
    let mut spaces: Vec<SpaceSummary> = Vec::new();
    app.until("space tree", |_, event| {
        if let Event::Spaces(list) = event {
            spaces.clone_from(list);
        }
        let find = |id: &str| spaces.iter().find(|s| s.room_id == id);
        find(&outer_id).is_some_and(|s| s.room_ids.contains(&deep_id))
            && find(&inner_id).is_some_and(|s| s.parent_id.as_deref() == Some(&outer_id))
    })
    .await?;
    let find = |id: &str| spaces.iter().find(|s| s.room_id == id);
    let outer_space = find(&outer_id).ok_or("no outer")?;
    assert_eq!(outer_space.depth, 0);
    assert!(outer_space.room_ids.contains(&chat_id));
    assert!(outer_space.room_ids.contains(&deep_id));
    let inner_space = find(&inner_id).ok_or("no inner")?;
    assert_eq!(inner_space.depth, 1);
    assert_eq!(inner_space.room_ids, std::slice::from_ref(&deep_id));

    // Browsing lists the unjoined room; joining it works.
    let extra_id = extra.room_id().to_string();
    app.send(Command::BrowseSpace {
        space_id: outer_id.clone(),
    })?;
    let mut children: Vec<SpaceChild> = Vec::new();
    app.until("hierarchy", |_, event| {
        if let Event::SpaceChildren {
            space_id,
            children: list,
            complete: true,
        } = event
            && *space_id == outer_id
        {
            children.clone_from(list);
            return true;
        }
        false
    })
    .await?;
    let listed = children
        .iter()
        .find(|c| c.room_id == extra_id)
        .ok_or("extra not listed")?;
    assert!(!listed.joined);
    assert!(children.iter().any(|c| c.room_id == chat_id && c.joined));
    assert!(children.iter().any(|c| c.room_id == inner_id && c.is_space));
    app.send(Command::JoinSpaceRoom {
        room_id: extra_id.clone(),
        via: listed.via.clone(),
    })?;
    app.until(
        "joined from the space",
        |_, event| matches!(event, Event::SpaceRoomJoined { room_id } if *room_id == extra_id),
    )
    .await?;

    // Threads: Alice starts one in "chat", Bob reads and answers it.
    alice
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await?;
    let chat_alice = alice
        .get_room(chat.room_id())
        .ok_or("alice lost the room")?;
    let root = chat_alice
        .send(RoomMessageEventContent::text_plain("thread root"))
        .await?
        .response
        .event_id;
    let mut reply = RoomMessageEventContent::text_plain("first reply");
    reply.relates_to = Some(Relation::Thread(Thread::plain(root.clone(), root.clone())));
    chat_alice.send(reply).await?;

    app.send(Command::OpenRoom {
        room_id: chat_id.clone(),
    })?;
    app.until("root shows its reply count", |app, _| {
        app.message(|m| m.event_id.as_deref() == Some(root.as_str()) && m.thread_replies == 1)
            .is_some()
    })
    .await?;
    // Replies stay out of the room timeline.
    assert!(app.texts().iter().all(|(text, _)| text != "first reply"));

    app.send(Command::OpenThread {
        room_id: chat_id.clone(),
        root_event_id: root.to_string(),
    })?;
    let mut thread: Vec<TimelineItem> = Vec::new();
    let has_text = |items: &[TimelineItem], wanted: &str| {
        items.iter().any(|item| {
            matches!(&item.kind, TimelineItemKind::Message(m)
                if matches!(&m.content, MessageContent::Text { body, .. } if body.as_str() == wanted))
        })
    };
    app.until("thread timeline", |_, event| {
        if let Event::ThreadTimeline { diffs, .. } = event {
            for diff in diffs.clone() {
                diff.apply(&mut thread);
            }
        }
        has_text(&thread, "thread root") && has_text(&thread, "first reply")
    })
    .await?;
    app.send(Command::SendThreadText {
        room_id: chat_id.clone(),
        body: Text::new("bob answers"),
    })?;
    app.until("own thread reply sent", |_, event| {
        if let Event::ThreadTimeline { diffs, .. } = event {
            for diff in diffs.clone() {
                diff.apply(&mut thread);
            }
        }
        thread.iter().any(|item| {
            matches!(&item.kind, TimelineItemKind::Message(m)
                if m.is_own && m.send_state == SendState::Sent
                    && matches!(&m.content, MessageContent::Text { body, .. } if body.as_str() == "bob answers"))
        })
    })
    .await?;
    // Alice sees Bob's reply inside the thread, and the summary counts both.
    app.send(Command::CloseThread)?;
    app.send(Command::LoadThreads {
        room_id: chat_id.clone(),
    })?;
    let mut entries: Vec<ThreadEntry> = Vec::new();
    app.until("thread list", |_, event| {
        if let Event::ThreadList { threads, .. } = event {
            entries.clone_from(threads);
            return threads
                .iter()
                .any(|t| t.root_id == root.as_str() && t.replies == 2);
        }
        false
    })
    .await?;
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0]
            .latest_sender
            .as_ref()
            .is_some_and(|u| u.user_id == bob_id.as_str())
    );
    assert!(!entries[0].unread, "the latest reply is the user's own");
    app.stop()?;
    Ok(())
}

#[test]
fn list_diff_apply_is_total() {
    let mut list = vec![1, 2, 3];
    ListDiff::Remove { index: 10 }.apply(&mut list);
    ListDiff::Set {
        index: 10,
        value: 0,
    }
    .apply(&mut list);
    ListDiff::Insert {
        index: 10,
        value: 0,
    }
    .apply(&mut list);
    ListDiff::PopFront.apply(&mut list);
    assert_eq!(list, [2, 3]);
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn public_profile_changes_round_trip() -> TestResult {
    use ferrolattice_core::ProfileAction;
    wait_for_server().await?;
    let name = unique("profile");
    let client = register(&name).await?;
    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&name).await?;
    app.send(Command::Profile(ProfileAction::Rename(Text::new(
        "New name",
    ))))?;
    app.until(
        "name saved",
        |_, e| matches!(e,Event::OwnProfile(Ok((Some(n),_))) if n.as_str()=="New name"),
    )
    .await?;
    assert_eq!(
        client.account().get_display_name().await?.as_deref(),
        Some("New name")
    );
    let path = dir.path().join("profile.png");
    image::RgbImage::new(72, 48).save(&path)?;
    app.send(Command::Profile(ProfileAction::Picture(path)))?;
    app.until("picture saved", |_, e| {
        matches!(e, Event::OwnProfile(Ok((_, Some(_)))))
    })
    .await?;
    assert!(client.account().get_avatar_url().await?.is_some());
    app.send(Command::Profile(ProfileAction::RemovePicture))?;
    app.until("picture removed", |_, e| {
        matches!(e, Event::OwnProfile(Ok((_, None))))
    })
    .await?;
    assert!(client.account().get_avatar_url().await?.is_none());
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn create_encrypted_group_invite_member_and_restore_draft() -> TestResult {
    wait_for_server().await?;
    let owner = unique("groupowner");
    register(&owner).await?;
    let guest = register(&unique("groupguest")).await?;
    let guest_id = guest
        .user_id()
        .ok_or("guest did not get a Matrix ID")?
        .as_str();

    let dir = tempfile::tempdir()?;
    let config = config(dir.path());
    let mut app = App::start(config.clone())?;
    app.login(&owner).await?;
    app.until("initial drafts", |_, event| {
        matches!(event, Event::Chat(ChatEvent::Drafts(_)))
    })
    .await?;
    app.send(Command::Chat(ChatCommand::CreateGroup(NewGroup {
        name: "Synthetic group".to_owned(),
        topic: Some("Synthetic description".to_owned()),
        avatar: None,
        encrypted: true,
        invite: vec![guest_id.to_owned()],
    })))?;
    let event = app
        .until("created group", |_, event| {
            matches!(
                event,
                Event::Chat(ChatEvent::ChatReady { created: true, .. })
            )
        })
        .await?;
    let Event::Chat(ChatEvent::ChatReady { room_id, .. }) = event else {
        return Err("wrong event".into());
    };

    app.until("group in synced room list", |app, _| {
        app.rooms
            .iter()
            .any(|room| room.room_id == room_id && room.name == "Synthetic group")
    })
    .await?;

    app.send(Command::Chat(ChatCommand::LoadRoomInfo {
        room_id: room_id.clone(),
    }))?;
    let event = app
        .until("group details", |_, event| {
            matches!(event, Event::Chat(ChatEvent::RoomInfo(_)))
        })
        .await?;
    let Event::Chat(ChatEvent::RoomInfo(details)) = event else {
        return Err("wrong event".into());
    };
    assert_eq!(details.room_id, room_id);
    assert_eq!(details.name, "Synthetic group");
    assert_eq!(details.topic.as_deref(), Some("Synthetic description"));
    assert!(details.is_encrypted && details.can_invite);

    app.send(Command::Chat(ChatCommand::LoadMembers {
        room_id: room_id.clone(),
    }))?;
    let event = app
        .until("group members", |_, event| {
            matches!(event, Event::Chat(ChatEvent::Members { room_id: id, .. }) if id == &room_id)
        })
        .await?;
    let Event::Chat(ChatEvent::Members { members, .. }) = event else {
        return Err("wrong event".into());
    };
    assert!(members.iter().any(|member| member.is_own));
    assert!(
        members
            .iter()
            .any(|member| member.invited && member.user.user_id == guest_id)
    );

    for draft in ["First draft", "Most recent draft"] {
        app.send(Command::Chat(ChatCommand::SaveDraft {
            room_id: room_id.clone(),
            text: Text::new(draft),
        }))?;
    }
    app.stop()?;

    let mut restored = App::start(config)?;
    restored
        .until("draft after restart", |_, event| {
            matches!(event, Event::Chat(ChatEvent::Drafts(drafts)) if drafts.iter().any(
                |draft| draft.room_id == room_id && draft.text.as_str() == "Most recent draft"
            ))
        })
        .await?;
    restored.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
#[allow(clippy::too_many_lines)]
async fn message_search_and_loading_history_up_to_a_hit() -> TestResult {
    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    let mut request = create_room::v3::Request::new();
    request.name = Some("search".to_owned());
    let room = alice.create_room(request).await?;
    room.invite_user_by_id(&bob_id).await?;
    // The needle comes first, so it ends up behind the newest page.
    room.send(RoomMessageEventContent::text_plain(
        "The Zeppelin lands at noon",
    ))
    .await?;
    for n in 0..90 {
        room.send(RoomMessageEventContent::text_plain(format!("filler {n}")))
            .await?;
    }

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&bob_name).await?;
    let id = room.room_id().to_owned();
    app.until("invite", |app, _| {
        app.room(&id).is_some_and(|r| r.is_invite)
    })
    .await?;
    app.send(Command::AcceptInvite {
        room_id: id.to_string(),
    })?;
    app.until("joined", |app, _| {
        app.room(&id).is_some_and(|r| !r.is_invite)
    })
    .await?;
    let room_id = id.to_string();
    app.send(Command::OpenRoom {
        room_id: room_id.clone(),
    })?;
    app.until("newest message", |app, _| {
        app.texts().iter().any(|(t, _)| t == "filler 89")
    })
    .await?;
    assert!(
        !app.texts().iter().any(|(t, _)| t.contains("Zeppelin")),
        "the needle starts outside the loaded page"
    );

    // Server-side search of an unencrypted chat (case and word order do not matter).
    app.send(Command::Chat(ChatCommand::SearchMessages {
        room_id: room_id.clone(),
        query: Text::new("zeppelin"),
    }))?;
    let event = app
        .until("search results", |_, e| {
            matches!(e, Event::Chat(ChatEvent::MessageSearch { .. }))
        })
        .await?;
    let Event::Chat(ChatEvent::MessageSearch {
        hits, local_only, ..
    }) = event
    else {
        return Err("not a search result".into());
    };
    assert!(!local_only, "an unencrypted chat is searched on the server");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].body.as_str(), "The Zeppelin lands at noon");
    assert!(!hits[0].is_own);

    // The hit is older than the loaded page: load history up to it.
    app.send(Command::Chat(ChatCommand::LoadUntil {
        room_id: room_id.clone(),
        event_id: hits[0].event_id.clone(),
    }))?;
    let event = app
        .until("history loaded", |_, e| {
            matches!(e, Event::Chat(ChatEvent::EventLoaded { .. }))
        })
        .await?;
    assert!(matches!(
        event,
        Event::Chat(ChatEvent::EventLoaded { found: true, .. })
    ));
    assert!(
        app.timeline.iter().any(|item| matches!(
            &item.kind,
            TimelineItemKind::Message(m) if m.event_id.as_deref() == Some(hits[0].event_id.as_str())
        )),
        "the message is part of the timeline now"
    );

    app.send(Command::RemoveSession)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn encrypted_chat_search_reads_the_stored_messages() -> TestResult {
    wait_for_server().await?;
    let name = unique("local");
    let client = register(&name).await?;
    let room = client.create_room(create_room::v3::Request::new()).await?;
    room.send_state_event(RoomEncryptionEventContent::new(
        EventEncryptionAlgorithm::MegolmV1AesSha2,
    ))
    .await?;
    let room_id = room.room_id().to_string();

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&name).await?;
    app.until("encrypted room", |app, _| {
        app.rooms.iter().any(|room| room.room_id == room_id)
    })
    .await?;
    app.send(Command::OpenRoom {
        room_id: room_id.clone(),
    })?;
    for text in [
        "Meet at the harbour",
        "Bring the lantern",
        "Harbour is closed",
    ] {
        app.send(Command::SendText {
            room_id: room_id.clone(),
            body: Text::new(text),
        })?;
    }
    app.until("messages sent", |app, _| {
        app.texts()
            .iter()
            .filter(|(_, state)| *state == SendState::Sent)
            .count()
            == 3
    })
    .await?;

    // The server cannot read the messages; the stored copies are searched.
    let mut found = None;
    for _ in 0..10 {
        app.send(Command::Chat(ChatCommand::SearchMessages {
            room_id: room_id.clone(),
            query: Text::new("HARBOUR"),
        }))?;
        let event = app
            .until("local search results", |_, e| {
                matches!(e, Event::Chat(ChatEvent::MessageSearch { .. }))
            })
            .await?;
        if let Event::Chat(ChatEvent::MessageSearch {
            hits, local_only, ..
        }) = event
        {
            assert!(local_only, "encrypted chats are searched locally");
            if hits.len() == 2 {
                found = Some(hits);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let hits = found.ok_or("the stored messages were not found")?;
    assert!(hits.iter().all(|h| h.is_own));
    assert!(hits[0].timestamp_ms >= hits[1].timestamp_ms, "newest first");
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
#[allow(clippy::too_many_lines)]
async fn polls_votes_end_and_locations() -> TestResult {
    use matrix_sdk::ruma::events::{
        poll::{
            start::PollKind,
            unstable_response::UnstablePollResponseEventContent,
            unstable_start::{
                NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers,
                UnstablePollStartContentBlock, UnstablePollStartEventContent,
            },
        },
        room::message::{LocationMessageEventContent, MessageType},
    };

    wait_for_server().await?;
    let alice = register(&unique("alice")).await?;
    let bob_name = unique("bob");
    let bob = register(&bob_name).await?;
    let bob_id = bob.user_id().ok_or("no bob id")?.to_owned();
    drop(bob);

    let dir = tempfile::tempdir()?;
    let mut app = App::start(config(dir.path()))?;
    app.login(&bob_name).await?;
    let room = alice.create_room(create_room::v3::Request::new()).await?;
    let room_id = room.room_id().to_owned();
    room.invite_user_by_id(&bob_id).await?;
    app.until("invite", |app, _| {
        app.room(&room_id).is_some_and(|r| r.is_invite)
    })
    .await?;
    app.send(Command::AcceptInvite {
        room_id: room_id.to_string(),
    })?;
    app.until("joined", |app, _| {
        app.room(&room_id).is_some_and(|r| !r.is_invite)
    })
    .await?;
    app.send(Command::OpenRoom {
        room_id: room_id.to_string(),
    })?;
    alice
        .sync_once(matrix_sdk::config::SyncSettings::default())
        .await?;
    let room = alice.get_room(&room_id).ok_or("alice lost the room")?;
    let rid = room_id.to_string();

    // Bob creates an undisclosed poll.
    app.send(Command::CreatePoll {
        room_id: rid.clone(),
        question: Text::new("Tea or coffee?"),
        answers: vec![Text::new("Tea"), Text::new("Coffee")],
        disclosed: false,
    })?;
    app.until("poll sent", |app, _| {
        app.message(|m| {
            m.send_state == SendState::Sent
                && m.event_id.is_some()
                && matches!(&m.content, MessageContent::Poll(p)
                    if p.question.as_str() == "Tea or coffee?"
                        && p.answers.len() == 2
                        && !p.disclosed
                        && p.can_end)
        })
        .is_some()
    })
    .await?;
    let (poll_id, poll_event) = app
        .message(|m| matches!(m.content, MessageContent::Poll(_)))
        .map(|(id, m)| (id.to_owned(), m.event_id.clone()))
        .ok_or("no poll")?;
    let poll_event = poll_event.ok_or("poll without event id")?;

    // Alice votes for "Tea" (a1); Bob sees one voter but no results yet.
    room.send(UnstablePollResponseEventContent::new(
        vec!["a1".to_owned()],
        poll_event.parse()?,
    ))
    .await?;
    app.until("alice voted", |app, _| {
        app.message(|m| {
            matches!(&m.content, MessageContent::Poll(p)
            if p.voters == 1 && p.answers.iter().all(|a| a.votes == 0 && !a.own))
        })
        .is_some()
    })
    .await?;

    // Bob votes for "Coffee" (a2), then changes to a1 and back.
    for (answer, expected) in [("a2", [false, true]), ("a1", [true, false])] {
        app.send(Command::VotePoll {
            room_id: rid.clone(),
            item_id: poll_id.clone(),
            answer_id: answer.to_owned(),
        })?;
        app.until("bob voted", |app, _| {
            app.message(|m| {
                matches!(&m.content, MessageContent::Poll(p)
                if p.voters == 2
                    && p.answers.iter().map(|a| a.own).collect::<Vec<_>>() == expected)
            })
            .is_some()
        })
        .await?;
    }
    app.send(Command::VotePoll {
        room_id: rid.clone(),
        item_id: poll_id.clone(),
        answer_id: "a2".to_owned(),
    })?;
    app.until("bob changed vote", |app, _| {
        app.message(|m| {
            matches!(&m.content, MessageContent::Poll(p)
            if p.answers.iter().map(|a| a.own).collect::<Vec<_>>() == [false, true])
        })
        .is_some()
    })
    .await?;

    // Ending reveals the counts.
    app.send(Command::EndPoll {
        room_id: rid.clone(),
        item_id: poll_id,
    })?;
    app.until("poll ended", |app, _| {
        app.message(|m| {
            matches!(&m.content, MessageContent::Poll(p)
            if p.ended
                && !p.can_end
                && p.voters == 2
                && p.answers.iter().map(|a| a.votes).collect::<Vec<_>>() == [1, 1])
        })
        .is_some()
    })
    .await?;

    // Alice's disclosed poll: Bob votes and sees the counts at once.
    let mut block = UnstablePollStartContentBlock::new(
        "Which day?",
        UnstablePollAnswers::try_from(vec![
            UnstablePollAnswer::new("mon", "Monday"),
            UnstablePollAnswer::new("tue", "Tuesday"),
        ])?,
    );
    block.kind = PollKind::Disclosed;
    room.send(UnstablePollStartEventContent::New(
        NewUnstablePollStartEventContent::plain_text("Which day?", block),
    ))
    .await?;
    app.until("alice's poll", |app, _| {
        app.message(|m| {
            matches!(&m.content, MessageContent::Poll(p)
            if p.question.as_str() == "Which day?" && p.disclosed && !p.can_end)
        })
        .is_some()
    })
    .await?;
    let theirs = app
        .message(|m| matches!(&m.content, MessageContent::Poll(p) if p.question.as_str() == "Which day?"))
        .map(|(id, _)| id.to_owned())
        .ok_or("no poll")?;
    app.send(Command::VotePoll {
        room_id: rid.clone(),
        item_id: theirs,
        answer_id: "tue".to_owned(),
    })?;
    app.until("vote in alice's poll", |app, _| {
        app.message(|m| {
            matches!(&m.content, MessageContent::Poll(p)
            if p.question.as_str() == "Which day?"
                && p.answers.iter().map(|a| (a.votes, a.own)).collect::<Vec<_>>()
                    == [(0, false), (1, true)])
        })
        .is_some()
    })
    .await?;

    // A location message.
    let mut location = LocationMessageEventContent::new(
        "Meeting point".to_owned(),
        "geo:51.507351,-0.127758".to_owned(),
    );
    location.body = "Meeting point".to_owned();
    room.send(RoomMessageEventContent::new(MessageType::Location(
        location,
    )))
    .await?;
    app.until("location", |app, _| {
        app.message(|m| {
            matches!(&m.content, MessageContent::Location(l)
            if l.latitude_e6 == 51_507_351
                && l.longitude_e6 == -127_758
                && l.description.as_str() == "Meeting point")
        })
        .is_some()
    })
    .await?;

    app.send(Command::CloseRoom)?;
    app.send(Command::Logout)?;
    app.until("logged out", |_, e| {
        *e == Event::Session(SessionState::LoggedOut)
    })
    .await?;
    app.stop()?;
    Ok(())
}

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
    BackendConfig, BackendHandle, Command, CoreError, Event, EventReceiver, ListDiff, MediaKind,
    MediaPurpose, MessageContent, MessageItem, PaginationState, RoomSummary, Secret, SendState,
    SessionState, SyncMode, SyncState, Text, TimelineItem, TimelineItemKind, spawn_with,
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

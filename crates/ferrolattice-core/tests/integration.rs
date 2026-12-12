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
    BackendConfig, BackendHandle, Command, CoreError, Event, EventReceiver, ListDiff,
    MessageContent, RoomSummary, Secret, SendState, SessionState, SyncState, Text, TimelineItem,
    TimelineItemKind, spawn_with,
};
use matrix_sdk::{
    Client,
    ruma::{
        OwnedRoomId,
        api::client::{account::register, room::create_room, uiaa},
        events::room::message::RoomMessageEventContent,
    },
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PASSWORD: &str = "correct horse battery staple";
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
            // Open registration still runs one user-interactive auth stage.
            let session = error
                .as_uiaa_response()
                .ok_or_else(|| format!("registration failed: {error}"))?
                .session
                .clone();
            let mut dummy = uiaa::Dummy::new();
            dummy.session = session;
            request.auth = Some(uiaa::AuthData::Dummy(dummy));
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
            matches!(e, Event::Sync(SyncState::Running(_)))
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

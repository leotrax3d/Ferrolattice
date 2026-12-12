//! End-to-end encryption tests against a real homeserver (`docker/compose.yml`):
//! encrypted direct chat, key backup + restore on a new session, emoji
//! verification between two sessions of one user.
//!
//! Opt-in like `integration.rs`:
//!
//! ```sh
//! docker compose -f docker/compose.yml up -d --wait
//! FERROLATTICE_TEST_HOMESERVER=http://localhost:6167 \
//!   cargo test -p ferrolattice-core --test e2ee -- --ignored --test-threads=1
//! ```

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ferrolattice_core::{
    BackendConfig, BackendHandle, Command, CoreError, CryptoCommand, CryptoEvent, Event,
    EventReceiver, ListDiff, MessageContent, RoomSummary, Secret, SessionState,
    SessionVerification, SyncMode, SyncState, Text, TimelineItem, TimelineItemKind,
    VerificationPhase, spawn_with,
};
use matrix_sdk::{
    Client,
    config::SyncSettings,
    ruma::{
        OwnedRoomId, UserId,
        api::client::{account::register, uiaa},
        events::room::message::{OriginalSyncRoomMessageEvent, RoomMessageEventContent},
    },
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PASSWORD: &str = "correct horse battery staple";
const REGISTRATION_TOKEN: &str = "ferrolattice-test";
const WAIT: Duration = Duration::from_secs(60);

fn homeserver() -> String {
    std::env::var("FERROLATTICE_TEST_HOMESERVER")
        .unwrap_or_else(|_| "http://localhost:6167".to_owned())
}

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{prefix}{nanos}")
}

async fn wait_for_server() -> TestResult {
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
    Err("homeserver not reachable".into())
}

/// Registers `username`; returns a logged-in SDK client with an in-memory
/// (crypto) store.
async fn register(username: &str) -> Result<Client, Box<dyn std::error::Error>> {
    let client = Client::builder()
        .homeserver_url(homeserver())
        .build()
        .await?;
    let mut request = register::v3::Request::new();
    request.username = Some(username.to_owned());
    request.password = Some(PASSWORD.to_owned());
    request.initial_device_display_name = Some("e2ee test".to_owned());
    if let Err(error) = client.matrix_auth().register(request.clone()).await {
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
    Ok(client)
}

/// Syncs `client` until `done` holds.
async fn sync_until(
    client: &Client,
    what: &str,
    mut done: impl FnMut(&Client) -> bool,
) -> TestResult {
    let deadline = tokio::time::Instant::now() + WAIT;
    let settings = SyncSettings::default().timeout(Duration::from_secs(2));
    while tokio::time::Instant::now() < deadline {
        client.sync_once(settings.clone()).await?;
        if done(client) {
            return Ok(());
        }
    }
    Err(format!("timed out syncing for {what}").into())
}

/// A backend plus the state rebuilt from its events.
struct App {
    handle: Option<BackendHandle>,
    events: EventReceiver,
    rooms: Vec<RoomSummary>,
    timeline: Vec<TimelineItem>,
    session: SessionVerification,
    _dir: tempfile::TempDir,
}

impl App {
    fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let (handle, events) = spawn_with(config(dir.path()))?;
        Ok(Self {
            handle: Some(handle),
            events,
            rooms: Vec::new(),
            timeline: Vec::new(),
            session: SessionVerification::Unknown,
            _dir: dir,
        })
    }

    fn send(&self, command: Command) -> Result<(), CoreError> {
        self.handle
            .as_ref()
            .ok_or(CoreError::BackendStopped)?
            .send(command)
    }

    fn crypto(&self, command: CryptoCommand) -> Result<(), CoreError> {
        self.send(Command::Crypto(command))
    }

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
                Event::Crypto(CryptoEvent::Status(status)) => self.session = status.session,
                _ => {}
            }
            if done(self, &event) {
                return Ok(event);
            }
            match event {
                Event::Error(error) => {
                    return Err(format!("unexpected error {error:?} waiting for {what}").into());
                }
                Event::Crypto(CryptoEvent::Failed(failure)) => {
                    return Err(format!("crypto failure {failure:?} waiting for {what}").into());
                }
                _ => {}
            }
        }
    }

    fn room(&self, room_id: &OwnedRoomId) -> Option<&RoomSummary> {
        self.rooms.iter().find(|r| r.room_id == room_id.as_str())
    }

    fn has_text(&self, text: &str) -> bool {
        self.timeline.iter().any(|item| {
            matches!(&item.kind, TimelineItemKind::Message(m)
                if matches!(&m.content, MessageContent::Text { body, .. } if body.as_str() == text))
        })
    }

    fn has_undecryptable(&self) -> bool {
        self.timeline.iter().any(|item| {
            matches!(&item.kind, TimelineItemKind::Message(m)
                if matches!(m.content, MessageContent::UnableToDecrypt { .. }))
        })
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

    async fn session_state(&mut self, wanted: SessionVerification) -> TestResult {
        if self.session != wanted {
            self.until("session verification state", |app, _| app.session == wanted)
                .await?;
        }
        Ok(())
    }

    /// Joins the invite `room_id` and opens it.
    async fn join_and_open(&mut self, room_id: &OwnedRoomId) -> TestResult {
        self.until("invite", |app, _| {
            app.room(room_id).is_some_and(|r| r.is_invite)
        })
        .await?;
        self.send(Command::AcceptInvite {
            room_id: room_id.to_string(),
        })?;
        self.until("joined", |app, _| {
            app.room(room_id).is_some_and(|r| !r.is_invite)
        })
        .await?;
        self.open(room_id)
    }

    fn open(&mut self, room_id: &OwnedRoomId) -> TestResult {
        self.timeline.clear();
        self.send(Command::OpenRoom {
            room_id: room_id.to_string(),
        })?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CoreError> {
        self.handle.take().map_or(Ok(()), BackendHandle::shutdown)
    }
}

fn config(dir: &Path) -> BackendConfig {
    BackendConfig::in_dir(dir)
}

/// Bob (SDK client) opens an encrypted DM with Alice (the app) and waits
/// until she has joined.
async fn dm_from_bob(
    bob: &Client,
    alice_id: &UserId,
    app: &mut App,
) -> Result<OwnedRoomId, Box<dyn std::error::Error>> {
    bob.sync_once(SyncSettings::default()).await?;
    let room = bob.create_dm(alice_id).await?;
    let room_id = room.room_id().to_owned();
    app.join_and_open(&room_id).await?;
    sync_until(bob, "alice joined", |bob| {
        bob.get_room(&room_id)
            .is_some_and(|room| room.joined_members_count() == 2)
    })
    .await?;
    Ok(room_id)
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn encrypted_dm_send_and_receive() -> TestResult {
    wait_for_server().await?;
    let alice_name = unique("alice");
    let alice_id = register(&alice_name)
        .await?
        .user_id()
        .ok_or("no id")?
        .to_owned();
    let bob = register(&unique("bob")).await?;
    let received = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let received = received.clone();
        bob.add_event_handler(move |event: OriginalSyncRoomMessageEvent| {
            let received = received.clone();
            async move {
                if let Ok(mut received) = received.lock() {
                    received.push(event.content.body().to_owned());
                }
            }
        });
    }

    let mut app = App::start()?;
    app.login(&alice_name).await?;
    // Cross-signing is set up on the first login, so this session is confirmed.
    app.session_state(SessionVerification::Verified).await?;

    let room_id = dm_from_bob(&bob, &alice_id, &mut app).await?;
    assert!(
        app.room(&room_id)
            .is_some_and(|r| r.is_encrypted == Some(true))
    );

    let room = bob.get_room(&room_id).ok_or("bob lost the room")?;
    assert!(room.latest_encryption_state().await?.is_encrypted());
    room.send(RoomMessageEventContent::text_plain("secret hello"))
        .await?;
    app.until("decrypted message", |app, _| app.has_text("secret hello"))
        .await?;

    app.send(Command::SendText {
        room_id: room_id.to_string(),
        body: Text::new("secret answer"),
    })?;
    sync_until(&bob, "bob decrypts the answer", |_| {
        received
            .lock()
            .is_ok_and(|r| r.iter().any(|body| body == "secret answer"))
    })
    .await?;
    // The SDK encrypts this attachment independently of the room event.
    // Verify that the app can download and decrypt the original bytes.
    let bytes = b"private attachment\x00\xff";
    room.send_attachment(
        "private.bin",
        &mime::APPLICATION_OCTET_STREAM,
        bytes.to_vec(),
        matrix_sdk::attachment::AttachmentConfig::new(),
    )
    .await?;
    let mut attachment = None;
    app.until("encrypted file", |app, _| {
        attachment = app.timeline.iter().find_map(|item| {
            let TimelineItemKind::Message(m) = &item.kind else {
                return None;
            };
            matches!(&m.content, MessageContent::Media { info, .. }
                if info.file_name == "private.bin")
            .then(|| item.id.clone())
        });
        attachment.is_some()
    })
    .await?;
    let item_id = attachment.ok_or("missing attachment")?;
    let dir = tempfile::tempdir()?;
    let saved = dir.path().join("download.bin");
    app.send(Command::FetchMedia {
        room_id: room_id.to_string(),
        item_id: item_id.clone(),
        purpose: ferrolattice_core::MediaPurpose::SaveTo(saved.clone()),
    })?;
    app.until(
        "file saved",
        |_, event| matches!(event, Event::MediaFetched { item_id: id, .. } if id == &item_id),
    )
    .await?;
    assert_eq!(std::fs::read(saved)?, bytes);
    app.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn key_backup_restores_history_on_new_session() -> TestResult {
    wait_for_server().await?;
    let alice_name = unique("alice");
    let alice_id = register(&alice_name)
        .await?
        .user_id()
        .ok_or("no id")?
        .to_owned();
    let bob = register(&unique("bob")).await?;

    let mut first = App::start()?;
    first.login(&alice_name).await?;
    first.session_state(SessionVerification::Verified).await?;
    let room_id = dm_from_bob(&bob, &alice_id, &mut first).await?;
    let room = bob.get_room(&room_id).ok_or("bob lost the room")?;
    room.send(RoomMessageEventContent::text_plain("kept in the backup"))
        .await?;
    first
        .until("decrypted message", |app, _| {
            app.has_text("kept in the backup")
        })
        .await?;

    first.crypto(CryptoCommand::EnableRecovery)?;
    let event = first
        .until("recovery key", |_, e| {
            matches!(e, Event::Crypto(CryptoEvent::RecoveryKeyCreated(_)))
        })
        .await?;
    let Event::Crypto(CryptoEvent::RecoveryKeyCreated(key)) = event else {
        return Err("wrong event".into());
    };
    assert!(!format!("{key:?}").contains(key.expose()));
    first.stop()?;

    // A new session cannot read the old message until the key is entered.
    let mut second = App::start()?;
    second.login(&alice_name).await?;
    second
        .session_state(SessionVerification::Unverified)
        .await?;
    second
        .until("room in list", |app, _| app.room(&room_id).is_some())
        .await?;
    second.open(&room_id)?;
    second
        .until("undecryptable message", |app, _| app.has_undecryptable())
        .await?;

    second.crypto(CryptoCommand::EnterRecoveryKey {
        key: Secret::new("EsTc wrong key"),
    })?;
    let event = second
        .until("wrong key rejected", |_, e| {
            matches!(e, Event::Crypto(CryptoEvent::Failed(_)))
        })
        .await?;
    assert!(matches!(
        event,
        Event::Crypto(CryptoEvent::Failed(
            ferrolattice_core::CryptoFailure::WrongRecoveryKey
        ))
    ));

    second.crypto(CryptoCommand::EnterRecoveryKey { key })?;
    second
        .until("recovery done", |_, e| {
            *e == Event::Crypto(CryptoEvent::RecoveryDone)
        })
        .await?;
    second
        .until("message restored from backup", |app, _| {
            app.has_text("kept in the backup")
        })
        .await?;
    second.session_state(SessionVerification::Verified).await?;
    second.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn emoji_verification_between_own_sessions() -> TestResult {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    wait_for_server().await?;
    let alice_name = unique("alice");
    drop(register(&alice_name).await?);

    let mut old = App::start()?;
    old.login(&alice_name).await?;
    old.session_state(SessionVerification::Verified).await?;

    let mut new = App::start()?;
    new.login(&alice_name).await?;
    new.session_state(SessionVerification::Unverified).await?;
    // Right after login the old session may not know the new device yet and
    // ignores its request; the backend then sends the request again.

    new.crypto(CryptoCommand::VerifyThisSession)?;
    compare_emojis(&mut new, &mut old, true).await?;
    new.session_state(SessionVerification::Verified).await?;

    devices_rename_and_sign_out(&mut new).await?;
    old.stop()?;
    new.stop()?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn emoji_verification_between_users() -> TestResult {
    wait_for_server().await?;
    let alice_name = unique("alice");
    let alice_id = register(&alice_name)
        .await?
        .user_id()
        .ok_or("no id")?
        .to_owned();
    let bob_name = unique("bob");
    let creator = register(&bob_name).await?;
    let mut alice = App::start()?;
    alice.login(&alice_name).await?;
    alice.session_state(SessionVerification::Verified).await?;
    let room_id = dm_from_bob(&creator, &alice_id, &mut alice).await?;
    let mut bob = App::start()?;
    bob.login(&bob_name).await?;
    bob.session_state(SessionVerification::Verified).await?;
    bob.until("direct chat", |app, _| app.room(&room_id).is_some())
        .await?;
    bob.open(&room_id)?;
    bob.crypto(CryptoCommand::VerifyUser {
        user_id: alice_id.to_string(),
    })?;
    compare_emojis(&mut bob, &mut alice, false).await?;
    bob.stop()?;
    alice.stop()?;
    Ok(())
}

async fn compare_emojis(new: &mut App, old: &mut App, own: bool) -> TestResult {
    new.until("request sent", |_, e| {
        matches!(e, Event::Crypto(CryptoEvent::Verification(_)))
    })
    .await?;
    let request = old
        .until("incoming request", |_, e| {
            matches!(e, Event::Crypto(CryptoEvent::Verification(v))
                if v.phase == VerificationPhase::Requested)
        })
        .await?;
    let Event::Crypto(CryptoEvent::Verification(request)) = request else {
        return Err("wrong event".into());
    };
    assert!(request.incoming);
    assert_eq!(request.is_self_verification, own);
    old.crypto(CryptoCommand::AcceptVerification {
        flow_id: request.flow_id.clone(),
    })?;

    let emojis = |e: &Event| match e {
        Event::Crypto(CryptoEvent::Verification(v)) => match &v.phase {
            VerificationPhase::Emojis(emojis) => Some((v.flow_id.clone(), emojis.clone())),
            _ => None,
        },
        _ => None,
    };
    let event = new
        .until("emojis on the new session", |_, e| emojis(e).is_some())
        .await?;
    let (new_flow, new_emojis) = emojis(&event).ok_or("no emojis")?;
    let event = old
        .until("emojis on the old session", |_, e| emojis(e).is_some())
        .await?;
    let (old_flow, old_emojis) = emojis(&event).ok_or("no emojis")?;
    assert_eq!(new_flow, old_flow);
    assert_eq!(new_emojis.len(), 7);
    let indices = |e: &[ferrolattice_core::SasEmoji]| e.iter().map(|e| e.index).collect::<Vec<_>>();
    assert_eq!(indices(&new_emojis), indices(&old_emojis));

    new.crypto(CryptoCommand::ConfirmEmojis {
        flow_id: new_flow.clone(),
    })?;
    old.crypto(CryptoCommand::ConfirmEmojis { flow_id: old_flow })?;
    let done = |_: &App, e: &Event| matches!(e, Event::Crypto(CryptoEvent::Verification(v)) if v.phase == VerificationPhase::Done);
    new.until("done on the new session", done).await?;
    old.until("done on the old session", done).await?;
    Ok(())
}

/// The device list shows both sessions (the new one confirmed); the old one
/// is renamed and signed out (the server asks for the password).
async fn devices_rename_and_sign_out(new: &mut App) -> TestResult {
    new.crypto(CryptoCommand::LoadDevices)?;
    let event = new
        .until("device list", |_, e| {
            matches!(e, Event::Crypto(CryptoEvent::Devices(_)))
        })
        .await?;
    let Event::Crypto(CryptoEvent::Devices(devices)) = event else {
        return Err("wrong event".into());
    };
    assert!(devices.len() >= 2);
    assert!(devices[0].is_current && devices[0].is_verified);
    let other = devices
        .iter()
        .find(|d| !d.is_current && d.display_name.as_deref() != Some("e2ee test"))
        .ok_or("old session missing")?
        .device_id
        .clone();

    new.crypto(CryptoCommand::RenameDevice {
        device_id: other.clone(),
        name: "Old laptop".to_owned(),
    })?;
    new.until("renamed", |_, e| {
        matches!(e, Event::Crypto(CryptoEvent::Devices(d))
            if d.iter().any(|d| d.display_name.as_deref() == Some("Old laptop")))
    })
    .await?;
    new.crypto(CryptoCommand::SignOutDevices {
        device_ids: vec![other.clone()],
        password: None,
    })?;
    new.until("password asked", |_, e| {
        *e == Event::Crypto(CryptoEvent::PasswordRequired)
    })
    .await?;
    new.crypto(CryptoCommand::SignOutDevices {
        device_ids: vec![other.clone()],
        password: Some(Secret::new(PASSWORD)),
    })?;
    new.until("signed out", |_, e| {
        *e == Event::Crypto(CryptoEvent::DevicesSignedOut)
    })
    .await?;
    new.until("device gone", |_, e| {
        matches!(e, Event::Crypto(CryptoEvent::Devices(d)) if d.iter().all(|d| d.device_id != other))
    })
    .await?;
    Ok(())
}

#[test]
fn list_diff_reset_replaces() {
    let mut list = vec![1, 2];
    ListDiff::Reset(vec![3]).apply(&mut list);
    assert_eq!(list, [3]);
}

#[tokio::test]
#[ignore = "needs a homeserver: docker compose -f docker/compose.yml up -d"]
async fn desktop_push_rules_and_quick_reply() -> TestResult {
    wait_for_server().await?;
    let alice_name = unique("alice");
    let alice_id = register(&alice_name)
        .await?
        .user_id()
        .ok_or("no id")?
        .to_owned();
    let bob = register(&unique("bob")).await?;
    let mut app = App::start()?;
    app.login(&alice_name).await?;
    app.session_state(SessionVerification::Verified).await?;
    let id = dm_from_bob(&bob, &alice_id, &mut app).await?;
    let room = bob.get_room(&id).ok_or("missing room")?;

    app.send(Command::SetMuted {
        room_id: id.to_string(),
        muted: true,
    })?;
    app.until("muted room", |app, _| {
        app.room(&id).is_some_and(|r| r.is_muted)
    })
    .await?;
    room.send(RoomMessageEventContent::text_plain("quiet"))
        .await?;
    app.until("muted message", |app, event| {
        assert!(!matches!(event, Event::Notification { .. }));
        app.has_text("quiet")
    })
    .await?;

    app.send(Command::SetMuted {
        room_id: id.to_string(),
        muted: false,
    })?;
    app.until("unmuted room", |app, _| {
        app.room(&id).is_some_and(|r| !r.is_muted)
    })
    .await?;
    app.send(Command::CloseRoom)?;
    room.send(RoomMessageEventContent::text_plain("loud"))
        .await?;
    let notice = app
        .until("notification", |_, event| {
            matches!(event, Event::Notification { .. })
        })
        .await?;
    assert!(
        matches!(&notice, Event::Notification { room_id, sender, body, .. }
        if room_id == id.as_str() && !sender.is_empty() && body.as_str() == "loud")
    );
    assert!(!format!("{notice:?}").contains("loud"));

    room.send(RoomMessageEventContent::text_plain("ping").add_mentions(
        matrix_sdk::ruma::events::Mentions::with_user_ids([alice_id.clone()]),
    ))
    .await?;
    app.until("mention alert", |_, event| {
        matches!(event, Event::Notification { room_id, mentions_me: true, body, .. }
            if room_id == id.as_str() && body.as_str() == "ping")
    })
    .await?;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    bob.add_event_handler(move |event: OriginalSyncRoomMessageEvent| {
        let tx = tx.clone();
        async move {
            if event.content.body() == "reply" {
                let _ = tx.send(());
            }
        }
    });
    app.send(Command::QuickReply {
        room_id: id.to_string(),
        body: Text::new("reply"),
    })?;
    sync_until(&bob, "encrypted notification reply", |_| {
        rx.try_recv().is_ok()
    })
    .await?;
    app.stop()?;
    Ok(())
}

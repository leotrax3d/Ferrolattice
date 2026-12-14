//! `MatrixRTC` via the SDK's Element Call widget API. Media stays in the browser.
mod bridge;

use crate::{
    Event,
    backend::{EventSink, Task},
};
use matrix_sdk::{
    Room,
    widget::{
        Capabilities, CapabilitiesProvider, ClientProperties, EncryptionSystem, Filter, Intent,
        MessageLikeEventFilter, StateEventFilter, VirtualElementCallWidgetConfig,
        VirtualElementCallWidgetProperties, WidgetDriver, WidgetSettings,
    },
};

#[derive(Default)]
pub(super) struct Calls {
    active: Option<Task>,
    watching: Option<Task>,
}

impl Calls {
    pub fn watch(&mut self, room: Option<Room>, events: EventSink) {
        self.watching = room.map(|room| {
            Task::spawn(async move {
                let mut updates = room.subscribe_info();
                let mut previous = None;
                loop {
                    let available = room.has_active_room_call();
                    if previous != Some(available) {
                        events.emit(Event::CallAvailable {
                            room_id: room.room_id().to_string(),
                            available,
                        });
                        previous = Some(available);
                    }
                    if updates.next().await.is_none() {
                        break;
                    }
                }
            })
        });
    }

    pub fn start(&mut self, room: Room, video: bool, events: EventSink) {
        if self.active.as_ref().is_some_and(Task::is_running) {
            return;
        }
        self.active = Some(Task::spawn(async move {
            let failed = run(room, video).await.is_err();
            events.emit(Event::CallEnded { failed });
        }));
    }

    pub fn end(&mut self, events: &EventSink) {
        self.active = None;
        events.emit(Event::CallEnded { failed: false });
    }
}

/// A ringing prompt belongs to this login only. Never ring for old sync
/// history, muted rooms, ignored users or notifications from another own device.
pub(super) fn incoming(client: &matrix_sdk::Client, events: EventSink) -> Task {
    use matrix_sdk::{
        notification_settings::RoomNotificationMode,
        ruma::{
            MilliSecondsSinceUnixEpoch as Timestamp,
            events::rtc::notification::{NotificationType, SyncRtcNotificationEvent},
        },
    };
    let since = Timestamp::now();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let handler = client.add_event_handler(move |event: SyncRtcNotificationEvent, room: Room| {
        if let Some(ev) = event.as_original()
            && matches!(ev.content.notification_type, NotificationType::Ring)
            && ev.origin_server_ts >= since
            && ev.sender != room.own_user_id()
            && room.state() == matrix_sdk::RoomState::Joined
            && ev
                .content
                .mentions
                .as_ref()
                .is_none_or(|m| m.room || m.user_ids.contains(room.own_user_id()))
        {
            let expires = ev.content.expiration_ts(ev.origin_server_ts, None);
            let _ = tx.try_send((room, ev.sender.clone(), ev.event_id.clone(), expires));
        }
        async {}
    });
    let guard = client.event_handler_drop_guard(handler);
    Task::spawn(async move {
        let _guard = guard;
        let mut ringing = None;
        while let Some((room, sender, id, expires)) = rx.recv().await {
            if room.client().is_user_ignored(&sender).await
                || matches!(
                    room.notification_mode().await,
                    Some(RoomNotificationMode::Mute)
                )
            {
                continue;
            }
            let ms = u64::from(expires.get())
                .saturating_sub(u64::from(Timestamp::now().get()))
                .min(60_000);
            if ms == 0 {
                continue;
            }
            let (subscription, mut declines) = room.subscribe_to_call_decline_events(&id);
            events.emit(Event::IncomingCall {
                room_id: room.room_id().to_string(),
                event_id: id.to_string(),
            });
            let sink = events.clone();
            ringing.replace(Task::spawn(async move {
                let _subscription = subscription;
                let _ = tokio::time::timeout(std::time::Duration::from_millis(ms), declines.recv())
                    .await;
                sink.emit(Event::RingEnded {
                    event_id: id.to_string(),
                });
            }));
        }
    })
}

// Limit this origin to the room data, membership changes and keys needed by
// MatrixRTC. Never grant arbitrary message history or state writes.
struct CallPermissions {
    user: String,
    membership: String,
}

impl CallPermissions {
    fn allowed(&self, filter: &Filter, write: bool) -> bool {
        match filter {
            Filter::State(StateEventFilter::WithTypeAndStateKey(kind, key)) if write => {
                kind.to_string() == "org.matrix.msc3401.call.member"
                    && (key == &self.user
                        || key == &self.membership
                        || key.strip_prefix('_') == Some(self.membership.as_str()))
            }
            Filter::State(
                StateEventFilter::WithType(kind) | StateEventFilter::WithTypeAndStateKey(kind, _),
            ) => {
                !write
                    && matches!(
                        kind.to_string().as_str(),
                        "m.room.create"
                            | "m.room.name"
                            | "m.room.member"
                            | "m.room.encryption"
                            | "org.matrix.msc3401.call.member"
                            | "org.matrix.msc4143.rtc.slot"
                            | "io.element.functional_members"
                    )
            }
            Filter::ToDevice(filter) => matches!(
                filter.event_type.to_string().as_str(),
                "io.element.call.encryption_keys" | "m.rtc.encryption_key"
            ),
            Filter::MessageLike(MessageLikeEventFilter::WithType(kind)) => {
                match kind.to_string().as_str() {
                    "org.matrix.msc4075.rtc.notification"
                    | "m.rtc.notification"
                    | "m.call.notify" => write,
                    "org.matrix.msc4310.rtc.decline" | "m.rtc.decline" => !write,
                    "m.rtc.member"
                    | "org.matrix.msc4143.rtc.member"
                    | "io.element.call.reaction" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

impl CapabilitiesProvider for CallPermissions {
    async fn acquire_capabilities(&self, mut requested: Capabilities) -> Capabilities {
        requested.read.retain(|f| self.allowed(f, false));
        requested.send.retain(|f| self.allowed(f, true));
        requested.download_file = false;
        requested
    }
}

fn intent(direct: bool, joining: bool, video: bool) -> Intent {
    match (direct, joining, video) {
        (true, false, false) => Intent::StartCallDmVoice,
        (true, true, false) => Intent::JoinExistingDmVoice,
        (true, false, true) => Intent::StartCallDm,
        (true, true, true) => Intent::JoinExistingDm,
        (false, true, _) => Intent::JoinExisting,
        (false, false, _) => Intent::StartCall,
    }
}

async fn run(room: Room, video: bool) -> Result<(), ()> {
    let bridge = bridge::bind().await.map_err(|_| ())?;
    let user = room.own_user_id().to_string();
    let client = room.client();
    let device = client.device_id().ok_or(())?;
    let permissions = CallPermissions {
        membership: format!("{user}_{device}_m.call"),
        user,
    };
    let direct = room.is_direct().await.map_err(|_| ())?;
    let encryption = room.latest_encryption_state().await.map_err(|_| ())?;
    if matches!(encryption, matrix_sdk_base::EncryptionState::Unknown) {
        return Err(());
    }
    let encrypted = encryption.is_encrypted();
    let settings = WidgetSettings::new_virtual_element_call_widget(
        VirtualElementCallWidgetProperties {
            element_call_url: "https://call.element.io/".into(),
            widget_id: "ferrolattice-call".into(),
            parent_url: Some(bridge.origin()),
            encryption: if encrypted {
                EncryptionSystem::PerParticipantKeys
            } else {
                EncryptionSystem::Unencrypted
            },
            ..Default::default()
        },
        VirtualElementCallWidgetConfig {
            intent: Some(intent(direct, room.has_active_room_call(), video)),
            skip_lobby: Some(false),
            confine_to_room: Some(true),
            app_prompt: Some(false),
            preload: Some(false),
            ..Default::default()
        },
    )
    .map_err(|_| ())?;
    let mut url = settings
        .generate_webview_url(
            &room,
            ClientProperties::new("io.github.leotrax3d.ferrolattice", None, None),
        )
        .await
        .map_err(|_| ())?;
    if !video {
        // SDK 0.20 lacks the group voice intent supported by Element Call.
        let mut fragment = url.fragment().ok_or(())?.to_owned();
        if !direct {
            fragment = fragment
                .replace("intent=start_call", "intent=start_call_voice")
                .replace("intent=join_existing", "intent=join_existing_voice");
        }
        fragment.push_str("&initialVideoEnabled=false");
        url.set_fragment(Some(&fragment));
    }
    let mut changes = room.subscribe_info();
    let joined = room.clone();
    let (driver, handle) = WidgetDriver::new(settings);
    tokio::select! {
        () = async {
            while joined.state() == matrix_sdk::RoomState::Joined && changes.next().await.is_some() {}
        } => Ok(()),
        result = driver.run(room, permissions) => result,
        result = bridge.serve(url, handle) => result.map_err(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_widget_to_call_events() {
        let p = CallPermissions {
            user: "@me:example.org".into(),
            membership: "@me:example.org_D_m.call".into(),
        };
        let state = |key: &str| {
            Filter::State(StateEventFilter::WithTypeAndStateKey(
                "org.matrix.msc3401.call.member".into(),
                key.to_owned(),
            ))
        };
        assert!(p.allowed(&state("_@me:example.org_D_m.call"), true));
        assert!(!p.allowed(&state("_@them:example.org_D_m.call"), true));
        let message =
            Filter::MessageLike(MessageLikeEventFilter::WithType("m.room.message".into()));
        assert!(!p.allowed(&message, false));
        assert!(!p.allowed(&message, true));
        assert_eq!(intent(true, true, false), Intent::JoinExistingDmVoice);
        assert_eq!(intent(true, false, true), Intent::StartCallDm);
    }
}

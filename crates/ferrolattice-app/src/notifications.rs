//! Native desktop alerts. Only the already-filtered display text reaches this
//! module. Room IDs stay in this process and are never included in an OS alert.

use std::{
    cell::RefCell,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub enum Action {
    Open(String),
    Reply(String, String),
}

#[derive(Clone, Default)]
struct Labels {
    open: String,
    reply: String,
}

struct Alert {
    room_id: String,
    sender: String,
    body: String,
    avatar: Option<PathBuf>,
    sound: bool,
    labels: Labels,
}

enum Request {
    Show(u64, Alert),
    Clear,
}

type Actions = mpsc::Sender<(u64, Action)>;
type Requests = UnboundedReceiver<Request>;

pub struct Notifications {
    tx: UnboundedSender<Request>,
    rx: mpsc::Receiver<(u64, Action)>,
    generation: Arc<AtomicU64>,
    labels: RefCell<Labels>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Notifications {
    pub fn new() -> Self {
        let (tx, requests) = unbounded_channel();
        let (actions, rx) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let active = generation.clone();
        let worker = std::thread::Builder::new()
            .name("ferrolattice-notifications".into())
            .spawn(move || {
                if native::run(requests, &actions, &active).is_err() {
                    tracing::debug!("native desktop notifications unavailable");
                }
            })
            .ok();
        Self {
            tx,
            rx,
            generation,
            labels: RefCell::default(),
            worker,
        }
    }

    pub fn set_labels(&self, open: String, reply: String) {
        self.labels.replace(Labels { open, reply });
    }

    pub fn show(
        &self,
        room_id: String,
        sender: String,
        body: String,
        avatar: Option<PathBuf>,
        sound: bool,
    ) {
        let alert = Alert {
            room_id,
            sender,
            body,
            avatar,
            sound,
            labels: self.labels.borrow().clone(),
        };
        let _ = self
            .tx
            .send(Request::Show(self.current_generation(), alert));
    }

    /// Removes visible alerts and immediately invalidates replies and clicks
    /// from the previous session, including callbacks already in flight.
    pub fn clear(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Request::Clear);
    }

    pub fn poll(&self) -> Option<Action> {
        let current = self.current_generation();
        self.rx
            .try_iter()
            .find_map(|(generation, action)| (generation == current).then_some(action))
    }

    fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        self.clear();
        // Closing the command stream lets the worker retract notifications
        // before exit. The desktop bus uses a bounded method timeout.
        let (closed, _) = unbounded_channel();
        drop(std::mem::replace(&mut self.tx, closed));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn markup(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\r' | '\n' => escaped.push(ch),
            ch if ch.is_ascii_control() => (),
            _ => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(target_os = "linux")]
mod native {
    use std::{collections::HashMap, time::Duration};

    use futures_util::{StreamExt as _, future::join_all};
    use zbus::{
        Proxy,
        connection::Builder,
        message::Message,
        zvariant::{OwnedValue, Value},
    };

    use super::{Action, Actions, Alert, AtomicU64, Ordering, Request, Requests, markup};

    const APP_NAME: &str = "Ferrolattice";
    const APP_ID: &str = "io.github.leotrax3d.Ferrolattice";

    enum Protocol {
        Freedesktop { markup: bool, replies: bool },
        Portal { version: u32 },
    }

    #[derive(PartialEq, Eq, Hash)]
    enum Id {
        Freedesktop(u32),
        Portal(String),
    }

    struct Room {
        id: String,
        generation: u64,
    }

    struct Session<'a> {
        proxy: Proxy<'a>,
        protocol: Protocol,
        shown: HashMap<Id, Room>,
        next_id: u64,
    }

    pub(super) fn run(
        requests: Requests,
        actions: &Actions,
        active: &AtomicU64,
    ) -> anyhow::Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(watch(requests, actions, active))
    }

    async fn watch(
        mut requests: Requests,
        actions: &Actions,
        active: &AtomicU64,
    ) -> anyhow::Result<()> {
        let connection = Builder::session()?
            .method_timeout(Duration::from_secs(2))
            .build()
            .await?;
        let (proxy, protocol) = if std::path::Path::new("/.flatpak-info").is_file() {
            portal(&connection).await?
        } else {
            match freedesktop(&connection).await {
                Ok(native) => native,
                Err(_) => portal(&connection).await?,
            }
        };
        let mut signals = proxy.receive_all_signals().await?;
        let mut session = Session {
            proxy,
            protocol,
            shown: HashMap::new(),
            next_id: 0,
        };
        loop {
            tokio::select! {
                request = requests.recv() => match request {
                    Some(Request::Show(generation, alert)) if generation == active.load(Ordering::Relaxed) => {
                        if session.show(generation, alert).await.is_err() {
                            tracing::debug!("desktop notification delivery failed");
                        }
                    }
                    Some(Request::Clear) => session.clear().await,
                    Some(Request::Show(..)) => {},
                    None => break,
                },
                signal = signals.next() => {
                    let Some(signal) = signal else { break; };
                    if let Some(action) = session.action(&signal) {
                        let _ = actions.send(action);
                    }
                }
            }
        }
        session.clear().await;
        Ok(())
    }

    async fn freedesktop(connection: &zbus::Connection) -> zbus::Result<(Proxy<'_>, Protocol)> {
        let service = "org.freedesktop.Notifications";
        let proxy = Proxy::new(
            connection,
            service,
            "/org/freedesktop/Notifications",
            service,
        )
        .await?;
        let capabilities: Vec<String> = proxy.call("GetCapabilities", &()).await?;
        let has = |wanted| capabilities.iter().any(|value| value == wanted);
        let protocol = Protocol::Freedesktop {
            markup: has("body-markup"),
            replies: has("inline-reply"),
        };
        Ok((proxy, protocol))
    }

    async fn portal(connection: &zbus::Connection) -> zbus::Result<(Proxy<'_>, Protocol)> {
        let proxy = Proxy::new(
            connection,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Notification",
        )
        .await?;
        let version = proxy.get_property("version").await?;
        Ok((proxy, Protocol::Portal { version }))
    }

    impl Session<'_> {
        async fn show(&mut self, generation: u64, alert: Alert) -> zbus::Result<()> {
            let previous = self
                .shown
                .iter()
                .find(|(_, room)| room.id == alert.room_id)
                .map(|(id, _)| id);
            let id = match self.protocol {
                Protocol::Freedesktop { markup, replies } => {
                    let replaces = match previous {
                        Some(Id::Freedesktop(id)) => *id,
                        _ => 0,
                    };
                    Id::Freedesktop(
                        post_freedesktop(&self.proxy, &alert, replaces, markup, replies).await?,
                    )
                }
                Protocol::Portal { version } => {
                    let id = if let Some(Id::Portal(id)) = previous {
                        id.clone()
                    } else {
                        self.next_id += 1;
                        format!("{}-{}", std::process::id(), self.next_id)
                    };
                    post_portal(&self.proxy, &alert, &id, version).await?;
                    Id::Portal(id)
                }
            };
            if previous.is_some_and(|previous| *previous != id) {
                self.shown.retain(|_, room| room.id != alert.room_id);
            }
            self.shown.insert(
                id,
                Room {
                    id: alert.room_id,
                    generation,
                },
            );
            Ok(())
        }

        async fn clear(&mut self) {
            let proxy = &self.proxy;
            join_all(self.shown.drain().map(|(id, _)| async move {
                let result = match id {
                    Id::Freedesktop(id) => {
                        proxy.call::<_, _, ()>("CloseNotification", &(id,)).await
                    }
                    Id::Portal(id) => proxy.call::<_, _, ()>("RemoveNotification", &(id,)).await,
                };
                if result.is_err() {
                    tracing::debug!("failed to remove desktop notification");
                }
            }))
            .await;
        }

        fn action(&mut self, message: &Message) -> Option<(u64, Action)> {
            let header = message.header();
            let body = message.body();
            let (id, reply) = match (header.member()?.as_str(), &self.protocol) {
                ("NotificationClosed", Protocol::Freedesktop { .. }) => {
                    let (id, _reason): (u32, u32) = body.deserialize().ok()?;
                    self.shown.remove(&Id::Freedesktop(id));
                    return None;
                }
                ("ActionInvoked", Protocol::Freedesktop { .. }) => {
                    let (id, action): (u32, &str) = body.deserialize().ok()?;
                    (Id::Freedesktop(id), (action == "default").then_some(None)?)
                }
                ("NotificationReplied", Protocol::Freedesktop { replies: true, .. }) => {
                    let (id, text): (u32, &str) = body.deserialize().ok()?;
                    (Id::Freedesktop(id), Some(text.trim().to_owned()))
                }
                ("ActionInvoked", Protocol::Portal { .. }) => {
                    let (id, action, parameters): (String, &str, Vec<OwnedValue>) =
                        body.deserialize().ok()?;
                    let reply = match action {
                        "open" => None,
                        "reply" => {
                            Some(<&str>::try_from(parameters.get(2)?).ok()?.trim().to_owned())
                        }
                        _ => return None,
                    };
                    (Id::Portal(id), reply)
                }
                _ => return None,
            };
            let room = self.shown.get(&id)?;
            let action = match reply {
                Some(text) if !text.is_empty() => Action::Reply(room.id.clone(), text),
                Some(_) => return None,
                None => Action::Open(room.id.clone()),
            };
            Some((room.generation, action))
        }
    }

    async fn post_freedesktop(
        proxy: &Proxy<'_>,
        alert: &Alert,
        replaces: u32,
        body_markup: bool,
        replies: bool,
    ) -> zbus::Result<u32> {
        let mut actions = vec!["default", alert.labels.open.as_str()];
        if replies && !alert.labels.reply.is_empty() {
            actions.extend(["inline-reply", alert.labels.reply.as_str()]);
        }
        let mut hints = HashMap::from([
            ("desktop-entry", Value::from(APP_ID)),
            ("category", Value::from("im.received")),
        ]);
        if alert.sound {
            hints.insert("sound-name", Value::from("message-new-instant"));
        } else {
            hints.insert("suppress-sound", Value::from(true));
        }
        if let Some(path) = alert.avatar.as_deref().and_then(std::path::Path::to_str) {
            hints.insert("image-path", Value::from(path));
        }
        let escaped;
        let body = if body_markup {
            escaped = markup(&alert.body);
            &escaped
        } else {
            &alert.body
        };
        proxy
            .call(
                "Notify",
                &(
                    APP_NAME,
                    replaces,
                    APP_ID,
                    &alert.sender,
                    body,
                    actions,
                    hints,
                    -1_i32,
                ),
            )
            .await
    }

    async fn post_portal(
        proxy: &Proxy<'_>,
        alert: &Alert,
        id: &str,
        version: u32,
    ) -> zbus::Result<()> {
        let mut properties = HashMap::from([
            ("title", Value::from(alert.sender.as_str())),
            ("body", Value::from(alert.body.as_str())),
            ("default-action", Value::from("open")),
        ]);
        if let Some(path) = &alert.avatar
            && let Ok(data) = std::fs::read(path)
        {
            // Serialized GLib BytesIcon. Passing actual bytes also works across
            // the sandbox boundary, where the server may not see this path.
            properties.insert("icon", Value::from(("bytes", Value::from(data))));
        }
        if version >= 2 {
            properties.insert(
                "sound",
                Value::from(if alert.sound { "default" } else { "silent" }),
            );
            properties.insert("category", Value::from("im.received"));
            let button = HashMap::from([
                ("action", Value::from("reply")),
                ("target", Value::from("reply")),
                ("purpose", Value::from("im.reply-with-text")),
            ]);
            properties.insert("buttons", Value::from(vec![button]));
        }
        proxy.call("AddNotification", &(id, properties)).await
    }
}

#[cfg(windows)]
mod native {
    use std::collections::HashMap;

    use windows::{
        Data::Xml::Dom::XmlDocument,
        Foundation::{IPropertyValue, TypedEventHandler},
        UI::Notifications::{
            ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
        },
        core::{HSTRING, Interface as _},
    };
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    use super::{Action, Actions, Alert, AtomicU64, Ordering, Request, Requests, markup};

    const APP_ID: &str = "Ferrolattice.Desktop";

    pub(super) fn run(
        mut requests: Requests,
        actions: &Actions,
        active: &AtomicU64,
    ) -> anyhow::Result<()> {
        // Register a stable per-user identity for unpackaged builds as well.
        // The installer can use the same AppUserModelID for its shortcut.
        let registry = RegKey::predef(HKEY_CURRENT_USER);
        let (identity, _) =
            registry.create_subkey(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?;
        identity.set_value("DisplayName", &"Ferrolattice")?;
        let app_id = HSTRING::from(APP_ID);
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&app_id)?;
        let mut shown = HashMap::new();
        if let Ok(history) = ToastNotificationManager::History() {
            let _ = history.ClearWithId(&app_id);
        }
        while let Some(request) = requests.blocking_recv() {
            match request {
                Request::Show(generation, alert)
                    if generation == active.load(Ordering::Relaxed) =>
                {
                    match show(&notifier, &alert, generation, actions.clone()) {
                        Ok(toast) => {
                            if let Some(previous) = shown.insert(alert.room_id, toast) {
                                let _ = notifier.Hide(&previous);
                            }
                        }
                        Err(_) => tracing::debug!("Windows toast delivery failed"),
                    }
                }
                Request::Clear => {
                    for (_, toast) in shown.drain() {
                        let _ = notifier.Hide(&toast);
                    }
                    if let Ok(history) = ToastNotificationManager::History() {
                        let _ = history.ClearWithId(&app_id);
                    }
                }
                Request::Show(..) => {}
            }
        }
        Ok(())
    }

    fn show(
        notifier: &ToastNotifier,
        alert: &Alert,
        generation: u64,
        actions: Actions,
    ) -> windows::core::Result<ToastNotification> {
        let title = markup(&alert.sender);
        let body = markup(&alert.body);
        let avatar = alert
            .avatar
            .as_ref()
            .and_then(|path| url::Url::from_file_path(path).ok())
            .map_or_else(String::new, |url| {
                format!(
                    r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#,
                    markup(url.as_str())
                )
            });
        let reply_control = if alert.labels.reply.is_empty() {
            String::new()
        } else {
            format!(
                r#"<actions><input id="answer" type="text" placeHolderContent="{0}"/><action content="{0}" activationType="foreground" arguments="reply" hint-inputId="answer"/></actions>"#,
                markup(&alert.labels.reply)
            )
        };
        let audio = if alert.sound {
            ""
        } else {
            r#"<audio silent="true"/>"#
        };
        let xml = format!(
            r#"<toast launch="open"><visual><binding template="ToastGeneric"><text>{title}</text><text>{body}</text>{avatar}</binding></visual>{reply_control}{audio}</toast>"#
        );
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(xml))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        let room_id = alert.room_id.clone();
        let activated = TypedEventHandler::new(
            move |_, args: windows::core::Ref<windows::core::IInspectable>| {
                if let Some(action) = args.as_ref().and_then(|args| action(args, &room_id)) {
                    let _ = actions.send((generation, action));
                }
                Ok(())
            },
        );
        toast.Activated(&activated)?;
        notifier.Show(&toast)?;
        Ok(toast)
    }

    fn action(args: &windows::core::IInspectable, room_id: &str) -> Option<Action> {
        let args = args.cast::<ToastActivatedEventArgs>().ok()?;
        match args.Arguments().ok()?.to_string_lossy().as_str() {
            "open" | "" => Some(Action::Open(room_id.to_owned())),
            "reply" => {
                let input = args
                    .UserInput()
                    .ok()?
                    .Lookup(&HSTRING::from("answer"))
                    .ok()?;
                let value = input
                    .cast::<IPropertyValue>()
                    .ok()?
                    .GetString()
                    .ok()?
                    .to_string_lossy();
                let value = value.trim();
                (!value.is_empty()).then(|| Action::Reply(room_id.to_owned(), value.to_owned()))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::markup;

    #[test]
    fn alert_markup_keeps_text_and_escapes_markup_delimiters() {
        assert_eq!(
            markup("A\0 & <b> \"hi\"\n'ü'"),
            "A &amp; &lt;b&gt; &quot;hi&quot;\n&apos;ü&apos;"
        );
    }
}

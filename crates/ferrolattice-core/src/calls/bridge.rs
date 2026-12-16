//! One ephemeral local origin per call. Only the SDK widget driver speaks Matrix.
//! The launch secret travels in a fragment, never a request path or referrer.

use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use matrix_sdk::widget::WidgetDriverHandle;
use tokio::{net::TcpListener, sync::watch, time::timeout};
use url::Url;

pub(super) struct Bridge {
    listener: TcpListener,
    host: String,
}

pub(super) async fn bind() -> Result<Bridge, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| e.to_string())?;
    let host = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .to_string();
    Ok(Bridge { listener, host })
}

struct Access {
    host: String,
    origin: String,
    token: String,
}

impl Access {
    fn allows(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::HOST)
            .is_some_and(|h| h == self.host.as_str())
            && headers
                .get(header::ORIGIN)
                .is_some_and(|h| h == self.origin.as_str())
            && headers
                .get("x-call-token")
                .is_some_and(|h| h == self.token.as_str())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
    Waiting,
    Connected,
    Closed,
}

struct Session {
    access: Access,
    widget: Url,
    driver: WidgetDriverHandle,
    active: watch::Sender<Activity>,
}

impl Bridge {
    pub(super) fn origin(&self) -> String {
        format!("http://{}", self.host)
    }

    pub(super) async fn serve(self, widget: Url, driver: WidgetDriverHandle) -> Result<(), String> {
        if widget.origin().ascii_serialization() != "https://call.element.io" {
            return Err("Invalid widget origin".into());
        }
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let token = format!("{:032x}", u128::from_le_bytes(bytes));
        let origin = self.origin();
        let launch = format!("{origin}/#{token}");
        let (active, mut activity) = watch::channel(Activity::Waiting);
        let session = Arc::new(Session {
            access: Access {
                host: self.host,
                origin,
                token,
            },
            widget,
            driver,
            active,
        });
        let app = routes(session);

        tokio::task::spawn_blocking(move || webbrowser::open(&launch))
            .await
            .map_err(|_| "Browser launch failed")?
            .map_err(|_| "Browser launch failed")?;

        tokio::select! {
            result = axum::serve(self.listener, app) => result.map_err(|e| e.to_string()),
            result = async {
                // A blocked iframe must not leave the UI in an active call forever.
                // Only a widget message counts as a successful handshake.
                timeout(Duration::from_secs(45), activity.changed()).await
                    .map_err(|_| "Call widget did not connect")?
                    .map_err(|_| "Call widget disconnected")?;
                while *activity.borrow_and_update() == Activity::Connected {
                    // Silent calls poll every 20 seconds. Allow background throttling.
                    if !matches!(timeout(Duration::from_mins(2), activity.changed()).await, Ok(Ok(()))) {
                        break;
                    }
                }
                Ok(())
            } => result,
        }
    }
}

fn routes(session: Arc<Session>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/relay.js", get(page))
        .route("/start", post(relay))
        .route("/send", post(relay))
        .route("/poll", post(relay))
        .route("/close", post(relay))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(session)
}

async fn page(State(session): State<Arc<Session>>, headers: HeaderMap, uri: Uri) -> Response {
    if headers
        .get(header::HOST)
        .is_none_or(|h| h != session.access.host.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (mime, body) = if uri.path() == "/" {
        ("text/html; charset=utf-8", include_str!("relay.html"))
    } else {
        ("text/javascript", include_str!("relay.js"))
    };
    let policy = format!(
        "default-src 'none'; script-src 'self'; connect-src 'self'; style-src 'unsafe-inline'; frame-src {}; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        session.widget.origin().ascii_serialization()
    );
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, &policy),
            (header::REFERRER_POLICY, "same-origin"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}

async fn relay(
    State(session): State<Arc<Session>>,
    headers: HeaderMap,
    uri: Uri,
    body: String,
) -> Response {
    if !session.access.allows(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Axum connections may briefly outlive the listener on cancellation.
    if session.active.is_closed() || *session.active.borrow() == Activity::Closed {
        return StatusCode::GONE.into_response();
    }
    let data = match uri.path() {
        "/start" => session.widget.to_string(),
        "/close" => {
            session.active.send_replace(Activity::Closed);
            return StatusCode::NO_CONTENT.into_response();
        }
        "/send" if session.driver.send(body) => String::new(),
        "/poll" => tokio::select! {
            () = session.active.closed() => return StatusCode::GONE.into_response(),
            message = timeout(Duration::from_secs(20), session.driver.recv()) => match message {
                Ok(Some(data)) => data,
                Ok(None) => return StatusCode::GONE.into_response(),
                Err(_) => String::new(),
            },
        },
        _ => return StatusCode::GONE.into_response(),
    };
    session.active.send_if_modified(|state| {
        if *state == Activity::Waiting && uri.path() == "/send" {
            *state = Activity::Connected;
        }
        *state == Activity::Connected
    });
    ([(header::CACHE_CONTROL, "no-store")], data).into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    #[tokio::test]
    async fn private_origin_per_call() -> Result<(), String> {
        let first = bind().await?;
        assert!(first.origin().starts_with("http://127.0.0.1:"));
        assert_ne!(first.origin(), bind().await?.origin());
        Ok(())
    }

    #[tokio::test]
    async fn local_call_lifecycle() -> Result<(), Box<dyn std::error::Error>> {
        use matrix_sdk::{
            reqwest::Client,
            widget::{WidgetDriver, WidgetSettings},
        };

        let bridge = bind().await?;
        let origin = bridge.origin();
        let widget = "https://call.element.io/#?widgetId=synthetic";
        let settings = WidgetSettings::new("synthetic".into(), true, widget)?;
        let (_driver, handle) = WidgetDriver::new(settings);
        let (active, mut updates) = watch::channel(Activity::Waiting);
        let app = routes(Arc::new(Session {
            access: Access {
                host: bridge.host,
                origin: origin.clone(),
                token: "synthetic".into(),
            },
            widget: Url::parse(widget)?,
            driver: handle,
            active,
        }));
        let server = tokio::spawn(async move { axum::serve(bridge.listener, app).await });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        let post = |path: &str| {
            client
                .post(format!("{origin}/{path}"))
                .header("origin", origin.as_str())
                .header("x-call-token", "synthetic")
        };

        let page = client.get(&origin).send().await?.error_for_status()?;
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
        assert!(
            page.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()?
                .contains("frame-ancestors 'none'")
        );
        assert!(!page.text().await?.contains("synthetic"));
        let denied = client.post(format!("{origin}/start")).send().await?;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(post("start").send().await?.text().await?, widget);
        assert!(matches!(*updates.borrow(), Activity::Waiting));
        post("send").body(r#"{"api":"fromWidget","action":"content_loaded","widgetId":"synthetic","requestId":"1","data":{}}"#)
            .send().await?.error_for_status()?;
        assert!(matches!(*updates.borrow_and_update(), Activity::Connected));
        assert_eq!(post("close").send().await?.status(), StatusCode::NO_CONTENT);
        assert!(matches!(*updates.borrow(), Activity::Closed));
        assert_eq!(post("start").send().await?.status(), StatusCode::GONE);
        server.abort();
        Ok(())
    }

    #[test]
    fn rejects_foreign_pages_rebinding_and_missing_or_wrong_tokens() {
        let access = Access {
            host: "127.0.0.1:1234".into(),
            origin: "http://127.0.0.1:1234".into(),
            token: "test".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:1234"),
        );
        assert!(!access.allows(&headers));
        headers.insert("x-call-token", HeaderValue::from_static("wrong"));
        assert!(!access.allows(&headers));
        headers.insert("x-call-token", HeaderValue::from_static("test"));
        assert!(access.allows(&headers));
        headers.insert(header::HOST, HeaderValue::from_static("external.example"));
        assert!(!access.allows(&headers));
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
        headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!access.allows(&headers));
    }
}

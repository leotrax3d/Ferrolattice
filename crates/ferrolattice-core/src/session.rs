//! Login, session persistence and restore.
//!
//! Layout on disk:
//! - `<data>/session.json`: [`SessionMeta`] (store ID, user ID, homeserver
//!   URL), no secrets.
//! - `<data>/stores/<store_id>/`: the `SQLite` state/crypto/event-cache stores,
//!   encrypted with a random passphrase.
//! - Keyring entry `Ferrolattice` / `<store_id>`: JSON [`SessionSecret`]
//!   holding the passphrase and the access/refresh tokens.

use std::{io::ErrorKind, num::NonZeroUsize, path::Path};

use matrix_sdk::{
    AuthSession, Client,
    authentication::{
        matrix::MatrixSession,
        oauth::{
            OAuthSession,
            registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
        },
    },
    config::RequestConfig,
    ruma::{
        api::client::{
            discovery::get_authorization_server_metadata::v1::Prompt,
            session::get_login_types::v3::LoginType,
        },
        serde::Raw,
    },
    sliding_sync::Version as SlidingSyncVersion,
    utils::{
        UrlOrQuery,
        local_server::{LocalServerBuilder, LocalServerResponse},
    },
};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    BackendConfig, CoreError, Event, HomeserverInfo, IdentityProvider, UserError,
    backend::EventSink,
};

/// Version of the `session.json` format.
const META_VERSION: u32 = 1;
/// Shown in the browser tab after a browser login.
const REDIRECT_PAGE: &str = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Ferrolattice</title></head>\
<body style=\"font-family:sans-serif;text-align:center;margin-top:20vh\">\
<p>Login complete. You can close this tab and return to Ferrolattice.</p>\
<p>Anmeldung abgeschlossen. Du kannst diesen Tab schließen und zu Ferrolattice zurückkehren.</p>\
</body></html>";
/// Home page announced during OAuth 2.0 client registration.
const CLIENT_URI: &str = "https://github.com/leotrax3d/ferrolattice";

/// Non-secret description of the stored session (`session.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct SessionMeta {
    pub version: u32,
    pub store_id: String,
    pub user_id: String,
    pub homeserver: String,
}

/// The keyring payload.
#[derive(Serialize, Deserialize)]
struct SessionSecret {
    passphrase: String,
    /// `None` while the login that created the store is still running.
    auth: Option<StoredAuth>,
}

#[derive(Serialize, Deserialize)]
enum StoredAuth {
    Matrix(MatrixSession),
    OAuth(OAuthSession),
}

/// A freshly created, not yet logged-in store.
pub(crate) struct NewStore {
    pub store_id: String,
    passphrase: String,
}

/// Random hex string from `bytes` bytes of OS randomness.
fn random_hex(bytes: usize) -> Result<String, CoreError> {
    let mut buffer = vec![0_u8; bytes];
    getrandom::fill(&mut buffer)
        .map_err(|error| CoreError::Io(std::io::Error::other(error.to_string())))?;
    Ok(buffer
        .iter()
        .fold(String::with_capacity(bytes * 2), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
}

/// Reads `session.json`, `None` if there is no stored session.
pub(crate) async fn load_meta(config: &BackendConfig) -> Result<Option<SessionMeta>, CoreError> {
    match tokio::fs::read(config.session_file()).await {
        Ok(bytes) => {
            let meta: SessionMeta = serde_json::from_slice(&bytes)?;
            if meta.version != META_VERSION {
                return Err(UserError::SessionCorrupted.into());
            }
            Ok(Some(meta))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn save_meta(config: &BackendConfig, meta: &SessionMeta) -> Result<(), CoreError> {
    tokio::fs::create_dir_all(&config.data_dir).await?;
    let path = config.session_file();
    let temp = path.with_extension("json.tmp");
    tokio::fs::write(&temp, serde_json::to_vec_pretty(meta)?).await?;
    tokio::fs::rename(&temp, &path).await?;
    Ok(())
}

/// Creates a store ID and passphrase and puts the passphrase into the
/// keyring right away, so a broken keyring fails before any network traffic.
pub(crate) async fn create_store(config: &BackendConfig) -> Result<NewStore, CoreError> {
    let store = NewStore {
        store_id: random_hex(16)?,
        passphrase: random_hex(32)?,
    };
    let secret = SessionSecret {
        passphrase: store.passphrase.clone(),
        auth: None,
    };
    config
        .secrets
        .set(&store.store_id, serde_json::to_string(&secret)?)
        .await?;
    Ok(store)
}

/// Builds a client on `store`. `server` is a server name, Matrix ID or URL
/// and goes through `.well-known` discovery.
pub(crate) async fn build_client(
    config: &BackendConfig,
    server: &str,
    store: &NewStore,
) -> Result<Client, CoreError> {
    let server = normalize_server(server);
    let client = client_builder()
        .server_name_or_homeserver_url(&server)
        .sqlite_store(config.store_dir(&store.store_id), Some(&store.passphrase))
        .handle_refresh_tokens()
        .build()
        .await?;
    select_sync_version(&client).await;
    Ok(client)
}

/// Common client settings: few retries, so failures reach the user quickly
/// (sync and the send queue retry on their own), and bounded parallelism.
fn client_builder() -> matrix_sdk::ClientBuilder {
    let builder = Client::builder();
    // Android's platform verifier requires a separate JVM component. Use the
    // Mozilla roots shipped with this build, retaining rustls hostname checks.
    #[cfg(target_os = "android")]
    let builder = builder
        .disable_built_in_root_certificates()
        .add_root_certificates(
            webpki_root_certs::TLS_SERVER_ROOT_CERTS
                .iter()
                .filter_map(|der| matrix_sdk::reqwest::Certificate::from_der(der).ok())
                .collect(),
        );
    builder
        .request_config(
            RequestConfig::new()
                .retry_limit(3)
                .max_concurrent_requests(NonZeroUsize::new(8)),
        )
        .with_encryption_settings(crate::crypto::encryption_settings())
        // Thread summaries on root messages and thread-focused timelines.
        .with_threading_support(matrix_sdk::ThreadingSupport::Enabled {
            with_subscriptions: false,
        })
}

/// Accepts `@alice:example.org` and plain server names / URLs.
fn normalize_server(server: &str) -> String {
    let server = server.trim();
    match server
        .strip_prefix('@')
        .and_then(|rest| rest.split_once(':'))
    {
        Some((_, server_name)) => server_name.to_owned(),
        None => server.to_owned(),
    }
}

/// Uses sliding sync if the server announces it, classic sync otherwise.
pub(crate) async fn select_sync_version(client: &Client) {
    let version = client
        .available_sliding_sync_versions()
        .await
        .into_iter()
        .next()
        .unwrap_or(SlidingSyncVersion::None);
    tracing::info!(?version, "selected sliding sync version");
    client.set_sliding_sync_version(version);
}

/// Answers [`crate::Command::CheckHomeserver`] with a throw-away in-memory client.
pub(crate) async fn check_homeserver(server: &str) -> Result<HomeserverInfo, CoreError> {
    let client = client_builder()
        .server_name_or_homeserver_url(normalize_server(server))
        .build()
        .await?;

    let mut supports_password = false;
    let mut supports_sso = false;
    let mut identity_providers = Vec::new();
    match client.matrix_auth().get_login_types().await {
        Ok(response) => {
            for flow in response.flows {
                match flow {
                    LoginType::Password(_) => supports_password = true,
                    LoginType::Sso(sso) => {
                        supports_sso = true;
                        identity_providers.extend(sso.identity_providers.into_iter().map(
                            |provider| IdentityProvider {
                                id: provider.id,
                                name: provider.name,
                            },
                        ));
                    }
                    _ => {}
                }
            }
        }
        Err(error) => tracing::warn!(%error, "could not fetch login types"),
    }
    let oauth = client.oauth().server_metadata().await.ok();
    let supports_registration = oauth
        .as_ref()
        .is_some_and(|metadata| metadata.prompt_values_supported.contains(&Prompt::Create));
    // MSC4108 rendezvous plus the OAuth device grant.
    let supports_qr_login = oauth
        .as_ref()
        .is_some_and(|metadata| metadata.device_authorization_endpoint.is_some())
        && client
            .unstable_features()
            .await
            .is_ok_and(|features| features.iter().any(|f| f.as_str() == "org.matrix.msc4108"));
    let supports_sliding_sync = !client.available_sliding_sync_versions().await.is_empty();

    Ok(HomeserverInfo {
        server: server.to_owned(),
        homeserver_url: client.homeserver().to_string(),
        supports_password,
        supports_oauth: oauth.is_some(),
        supports_registration,
        supports_sso,
        identity_providers,
        supports_qr_login,
        supports_sliding_sync,
    })
}

/// Password login on a client from [`build_client`].
pub(crate) async fn login_password(
    client: &Client,
    config: &BackendConfig,
    username: &str,
    password: &str,
) -> Result<(), CoreError> {
    client
        .matrix_auth()
        .login_username(username.trim(), password)
        .initial_device_display_name(&config.device_name)
        .request_refresh_token()
        .send()
        .await?;
    Ok(())
}

/// Browser login: OAuth 2.0 if the server supports it, legacy SSO otherwise.
pub(crate) async fn login_browser(
    client: &Client,
    config: &BackendConfig,
    identity_provider: Option<&str>,
    events: &EventSink,
) -> Result<(), CoreError> {
    if client.oauth().server_metadata().await.is_ok() {
        login_oauth(client, events, false).await
    } else {
        login_sso(client, config, identity_provider, events).await
    }
}

/// Uses the server's own registration page and finishes the OAuth sign-in.
pub(crate) async fn register_browser(client: &Client, events: &EventSink) -> Result<(), CoreError> {
    let supports_registration = client
        .oauth()
        .server_metadata()
        .await
        .is_ok_and(|metadata| metadata.prompt_values_supported.contains(&Prompt::Create));
    if !supports_registration {
        return Err(UserError::LoginMethodUnsupported.into());
    }
    login_oauth(client, events, true).await
}

async fn login_oauth(client: &Client, events: &EventSink, register: bool) -> Result<(), CoreError> {
    let (redirect_uri, redirect) = LocalServerBuilder::new()
        .response(LocalServerResponse::Html(REDIRECT_PAGE.to_owned()))
        .spawn()
        .await?;
    let metadata = client_metadata(&redirect_uri)?;
    let oauth = client.oauth();
    let builder = oauth.login(redirect_uri, None, Some(metadata.into()), None);
    let builder = if register {
        builder.prompt(vec![Prompt::Create])
    } else {
        builder
    };
    let authorization = builder.build().await?;

    open_browser(authorization.url.as_str(), events).await;

    let Some(query) = redirect.await else {
        oauth.abort_login(&authorization.state).await;
        return Err(UserError::LoginCancelled.into());
    };
    oauth.finish_login(UrlOrQuery::Query(query.0)).await?;
    Ok(())
}

fn client_metadata(redirect_uri: &Url) -> Result<Raw<ClientMetadata>, CoreError> {
    let client_uri = Url::parse(CLIENT_URI)
        .map_err(|error| CoreError::Io(std::io::Error::other(error.to_string())))?;
    let mut metadata = ClientMetadata::new(
        ApplicationType::Native,
        vec![OAuthGrantType::AuthorizationCode {
            redirect_uris: vec![redirect_uri.clone()],
        }],
        Localized::new(client_uri, []),
    );
    metadata.client_name = Some(Localized::new("Ferrolattice".to_owned(), []));
    Ok(Raw::new(&metadata)?)
}

async fn login_sso(
    client: &Client,
    config: &BackendConfig,
    identity_provider: Option<&str>,
    events: &EventSink,
) -> Result<(), CoreError> {
    let events = events.clone();
    let mut builder = client
        .matrix_auth()
        .login_sso(move |url| async move {
            open_browser(&url, &events).await;
            Ok(())
        })
        .initial_device_display_name(&config.device_name)
        .server_builder(
            LocalServerBuilder::new().response(LocalServerResponse::Html(REDIRECT_PAGE.to_owned())),
        )
        .request_refresh_token();
    if let Some(provider) = identity_provider {
        builder = builder.identity_provider_id(provider);
    }
    builder.send().await.map_err(|error| {
        // The SSO builder reports a closed redirect listener as an I/O error.
        if matches!(error, matrix_sdk::Error::Io(_)) {
            CoreError::User(UserError::LoginCancelled)
        } else {
            error.into()
        }
    })?;
    Ok(())
}

async fn open_browser(url: &str, events: &EventSink) {
    events.emit(Event::LoginInBrowser {
        url: url.to_owned(),
    });
    let owned = url.to_owned();
    let opened = tokio::task::spawn_blocking(move || webbrowser::open(&owned)).await;
    if !matches!(opened, Ok(Ok(()))) {
        tracing::warn!("could not open the browser");
        events.emit(Event::Error(UserError::BrowserUnavailable));
    }
}

/// Stores the logged-in session of `client` (tokens into the keyring entry
/// of `store_id`, metadata into `session.json`).
pub(crate) async fn persist_session(
    config: &BackendConfig,
    client: &Client,
    store_id: &str,
) -> Result<SessionMeta, CoreError> {
    let secret = config
        .secrets
        .get(store_id)
        .await?
        .ok_or(UserError::SessionCorrupted)?;
    let mut secret: SessionSecret = serde_json::from_str(&secret)?;
    secret.auth = Some(match client.session() {
        Some(AuthSession::Matrix(session)) => StoredAuth::Matrix(session),
        Some(AuthSession::OAuth(session)) => StoredAuth::OAuth(*session),
        _ => return Err(UserError::NotLoggedIn.into()),
    });
    config
        .secrets
        .set(store_id, serde_json::to_string(&secret)?)
        .await?;

    let user_id = client.user_id().ok_or(UserError::NotLoggedIn)?.to_string();
    let meta = SessionMeta {
        version: META_VERSION,
        store_id: store_id.to_owned(),
        user_id,
        homeserver: client.homeserver().to_string(),
    };
    save_meta(config, &meta).await?;
    Ok(meta)
}

/// Rebuilds the client of a stored session.
pub(crate) async fn restore(
    config: &BackendConfig,
    meta: &SessionMeta,
) -> Result<Client, CoreError> {
    let secret = config
        .secrets
        .get(&meta.store_id)
        .await?
        .ok_or(UserError::SessionCorrupted)?;
    let secret: SessionSecret = serde_json::from_str(&secret)?;
    let auth = secret.auth.ok_or(UserError::SessionCorrupted)?;

    let client = client_builder()
        .homeserver_url(&meta.homeserver)
        .sqlite_store(config.store_dir(&meta.store_id), Some(&secret.passphrase))
        .handle_refresh_tokens()
        .build()
        .await?;
    match auth {
        StoredAuth::Matrix(session) => client.restore_session(session).await?,
        StoredAuth::OAuth(session) => client.restore_session(session).await?,
    }
    if client.user_id().map(ToString::to_string).as_deref() != Some(meta.user_id.as_str()) {
        return Err(UserError::SessionCorrupted.into());
    }
    select_sync_version(&client).await;
    Ok(client)
}

/// Deletes everything of a session: keyring entry, store, `session.json`
/// and the avatar and media caches. Missing parts are fine. Every part is
/// attempted even if an earlier one fails (a locked keyring must not keep
/// decrypted media on disk); the first error is returned.
pub(crate) async fn wipe(config: &BackendConfig, store_id: Option<&str>) -> Result<(), CoreError> {
    let mut results = Vec::new();
    if let Some(store_id) = store_id {
        results.push(config.secrets.delete(store_id).await);
        results.push(remove_dir(&config.store_dir(store_id)).await);
    }
    results.push(match tokio::fs::remove_file(config.session_file()).await {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    });
    results.push(remove_dir(&config.avatar_dir()).await);
    results.push(remove_dir(&config.media_dir()).await);
    results.into_iter().collect()
}

/// Deletes stores that no session refers to, e.g. after a failed login or a
/// logout whose store was still locked (Windows).
pub(crate) async fn remove_orphaned_stores(config: &BackendConfig, keep: Option<&str>) {
    let stores = config.data_dir.join("stores");
    let Ok(mut entries) = tokio::fs::read_dir(&stores).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if Some(name) == keep {
            continue;
        }
        tracing::info!("removing orphaned store");
        if let Err(error) = config.secrets.delete(name).await {
            tracing::warn!(%error, "could not delete orphaned keyring entry");
        }
        if let Err(error) = remove_dir(&entry.path()).await {
            tracing::warn!(%error, "could not delete orphaned store");
        }
    }
}

/// `SQLite` pool workers can still hold the database briefly after the last
/// SDK client drops. Windows refuses to delete those files until they close.
pub(crate) async fn remove_dir(path: &Path) -> Result<(), CoreError> {
    let mut delays = [25, 50, 100, 200, 400, 800].into_iter();
    loop {
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                if cfg!(windows)
                    && (matches!(
                        error.kind(),
                        ErrorKind::PermissionDenied | ErrorKind::DirectoryNotEmpty
                    ) || matches!(error.raw_os_error(), Some(32 | 33)))
                    && let Some(ms) = delays.next()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                } else {
                    return Err(error.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_hex_has_expected_length_and_differs() -> Result<(), CoreError> {
        let a = random_hex(32)?;
        let b = random_hex(32)?;
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        Ok(())
    }

    #[test]
    fn normalize_server_accepts_matrix_ids() {
        assert_eq!(normalize_server("@alice:example.org"), "example.org");
        assert_eq!(normalize_server(" example.org "), "example.org");
        assert_eq!(
            normalize_server("https://matrix.example.org"),
            "https://matrix.example.org"
        );
    }

    #[tokio::test]
    async fn meta_roundtrip_and_wipe() -> Result<(), CoreError> {
        let dir = tempfile::tempdir()?;
        let config = BackendConfig::in_dir(dir.path());
        assert_eq!(load_meta(&config).await?, None);

        let store = create_store(&config).await?;
        tokio::fs::create_dir_all(config.store_dir(&store.store_id)).await?;
        let meta = SessionMeta {
            version: META_VERSION,
            store_id: store.store_id.clone(),
            user_id: "@a:b".to_owned(),
            homeserver: "http://localhost".to_owned(),
        };
        save_meta(&config, &meta).await?;
        assert_eq!(load_meta(&config).await?, Some(meta));
        assert!(config.secrets.get(&store.store_id).await?.is_some());

        wipe(&config, Some(&store.store_id)).await?;
        assert_eq!(load_meta(&config).await?, None);
        assert!(config.secrets.get(&store.store_id).await?.is_none());
        assert!(!config.store_dir(&store.store_id).exists());
        Ok(())
    }

    #[tokio::test]
    async fn orphaned_stores_are_removed() -> Result<(), CoreError> {
        let dir = tempfile::tempdir()?;
        let config = BackendConfig::in_dir(dir.path());
        tokio::fs::create_dir_all(config.store_dir("keep")).await?;
        tokio::fs::create_dir_all(config.store_dir("orphan")).await?;
        remove_orphaned_stores(&config, Some("keep")).await;
        assert!(config.store_dir("keep").exists());
        assert!(!config.store_dir("orphan").exists());
        Ok(())
    }

    #[tokio::test]
    async fn restore_without_keyring_entry_is_corrupted() -> Result<(), CoreError> {
        let dir = tempfile::tempdir()?;
        let config = BackendConfig::in_dir(dir.path());
        let meta = SessionMeta {
            version: META_VERSION,
            store_id: "missing".to_owned(),
            user_id: "@a:b".to_owned(),
            homeserver: "http://localhost".to_owned(),
        };
        let error = restore(&config, &meta).await.err();
        assert_eq!(
            error.map(|e| e.user_error()),
            Some(UserError::SessionCorrupted)
        );
        Ok(())
    }
}

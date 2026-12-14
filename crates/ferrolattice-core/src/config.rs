//! Where the backend keeps its files and secrets.

#[cfg(target_os = "android")]
use keyring_core as keyring;
use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use crate::CoreError;

/// Keyring service name; the account name is the store ID of a session.
const KEYRING_SERVICE: &str = "Ferrolattice";

/// Backend configuration: directories and the secret storage.
#[derive(Debug, Clone)]
pub struct BackendConfig {
    /// Persistent data: `session.json` (no secrets) and the encrypted `SQLite`
    /// stores under `stores/<id>/`.
    pub data_dir: PathBuf,
    /// Disposable data: avatar thumbnails under `avatars/`.
    pub cache_dir: PathBuf,
    /// Where the store passphrase and session tokens are kept.
    pub secrets: SecretStorage,
    /// Device name shown in the user's session list on the server.
    pub device_name: String,
}

impl BackendConfig {
    /// The platform directories (`~/.local/share/ferrolattice`,
    /// `%APPDATA%\Ferrolattice\…`) and the OS keyring.
    ///
    /// # Errors
    ///
    /// Fails if the system has no home directory.
    #[cfg(not(target_os = "android"))]
    pub fn platform_default() -> Result<Self, CoreError> {
        let dirs = directories::ProjectDirs::from("org", "Ferrolattice", "Ferrolattice")
            .ok_or(CoreError::NoDataDir)?;
        Ok(Self {
            data_dir: dirs.data_dir().to_owned(),
            cache_dir: dirs.cache_dir().to_owned(),
            secrets: SecretStorage::Keyring,
            device_name: "Ferrolattice".to_owned(),
        })
    }

    /// Android requires an explicit app-private path supplied by the activity.
    ///
    /// # Errors
    ///
    /// Always returns [`CoreError::NoDataDir`]. Use [`Self::android`] instead.
    #[cfg(target_os = "android")]
    pub fn platform_default() -> Result<Self, CoreError> {
        Err(CoreError::NoDataDir)
    }

    /// Use the activity's internal files directory after Android has initialized
    /// the NDK context. The store encrypts preferences with Android Keystore.
    ///
    /// # Errors
    ///
    /// Fails for a relative path or if the secure store cannot be initialized.
    #[cfg(target_os = "android")]
    pub fn android(files: &Path) -> Result<Self, CoreError> {
        if !files.is_absolute() {
            return Err(CoreError::NoDataDir);
        }
        keyring::set_default_store(android_native_keyring_store::Store::new()?);
        Ok(Self {
            data_dir: files.join("data"),
            cache_dir: files.join("cache"),
            secrets: SecretStorage::Keyring,
            device_name: "Ferrolattice (Android)".to_owned(),
        })
    }

    /// Everything below `dir`, secrets in memory. For tests: nothing touches
    /// the user's real data or keyring.
    #[must_use]
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            secrets: SecretStorage::Memory(MemorySecrets::default()),
            device_name: "Ferrolattice (test)".to_owned(),
        }
    }

    pub(crate) fn session_file(&self) -> PathBuf {
        self.data_dir.join("session.json")
    }

    pub(crate) fn store_dir(&self, store_id: &str) -> PathBuf {
        self.data_dir.join("stores").join(store_id)
    }

    pub(crate) fn avatar_dir(&self) -> PathBuf {
        self.cache_dir.join("avatars")
    }

    /// Thumbnails, viewer images and downloaded files of media messages.
    pub(crate) fn media_dir(&self) -> PathBuf {
        self.cache_dir.join("media")
    }

    /// Creates the data and cache directories and restricts them to the
    /// current user (mode 0700 on Unix; Windows profile folders already are
    /// private). The cache holds decrypted media and the data directory the
    /// stores, so other local users must not even list them.
    pub(crate) async fn prepare_dirs(&self) -> std::io::Result<()> {
        for dir in [&self.data_dir, &self.cache_dir] {
            tokio::fs::create_dir_all(dir).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
            }
        }
        Ok(())
    }
}

/// Storage for the per-session secret (store passphrase + tokens).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SecretStorage {
    /// The OS keyring (Secret Service on Linux, Credential Manager on Windows, Android Keystore).
    Keyring,
    /// Process memory, shared between clones. Only for tests.
    Memory(MemorySecrets),
}

/// In-memory secret map for tests. `Debug` does not print values.
#[derive(Clone, Default)]
pub struct MemorySecrets(Arc<Mutex<HashMap<String, String>>>);

impl fmt::Debug for MemorySecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.0.lock().unwrap_or_else(PoisonError::into_inner).len();
        write!(f, "MemorySecrets({len} entries)")
    }
}

impl SecretStorage {
    /// Reads the secret for `account`, `None` if there is none.
    pub(crate) async fn get(&self, account: &str) -> Result<Option<String>, CoreError> {
        match self {
            Self::Keyring => {
                let account = account.to_owned();
                blocking(move || {
                    let entry = keyring::Entry::new(KEYRING_SERVICE, &account)?;
                    match entry.get_password() {
                        Ok(secret) => Ok(Some(secret)),
                        Err(keyring::Error::NoEntry) => Ok(None),
                        Err(error) => Err(error.into()),
                    }
                })
                .await
            }
            Self::Memory(map) => Ok(map
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(account)
                .cloned()),
        }
    }

    /// Stores (or replaces) the secret for `account`.
    pub(crate) async fn set(&self, account: &str, secret: String) -> Result<(), CoreError> {
        match self {
            Self::Keyring => {
                let account = account.to_owned();
                blocking(move || {
                    keyring::Entry::new(KEYRING_SERVICE, &account)?.set_password(&secret)?;
                    Ok(())
                })
                .await
            }
            Self::Memory(map) => {
                map.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(account.to_owned(), secret);
                Ok(())
            }
        }
    }

    /// Deletes the secret for `account`; succeeds if there is none.
    pub(crate) async fn delete(&self, account: &str) -> Result<(), CoreError> {
        match self {
            Self::Keyring => {
                let account = account.to_owned();
                blocking(move || {
                    match keyring::Entry::new(KEYRING_SERVICE, &account)?.delete_credential() {
                        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                        Err(error) => Err(error.into()),
                    }
                })
                .await
            }
            Self::Memory(map) => {
                map.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(account);
                Ok(())
            }
        }
    }
}

/// Keyring calls block (D-Bus round trips); keep them off the runtime thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, CoreError> + Send + 'static,
) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| CoreError::User(crate::UserError::KeyringUnavailable))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_secrets_roundtrip_and_hide_values() -> Result<(), CoreError> {
        let storage = SecretStorage::Memory(MemorySecrets::default());
        assert_eq!(storage.get("a").await?, None);
        storage.set("a", "s3cret".to_owned()).await?;
        assert_eq!(storage.get("a").await?.as_deref(), Some("s3cret"));
        assert!(!format!("{storage:?}").contains("s3cret"));
        storage.delete("a").await?;
        storage.delete("a").await?;
        assert_eq!(storage.get("a").await?, None);
        Ok(())
    }

    #[test]
    fn test_config_stays_in_dir() {
        let config = BackendConfig::in_dir(Path::new("/tmp/x"));
        assert!(config.session_file().starts_with("/tmp/x"));
        assert!(config.store_dir("abc").starts_with("/tmp/x"));
        assert!(config.avatar_dir().starts_with("/tmp/x"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn prepared_dirs_are_private() -> Result<(), CoreError> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir()?;
        let config = BackendConfig::in_dir(dir.path());
        std::fs::create_dir_all(&config.cache_dir)?;
        std::fs::set_permissions(&config.cache_dir, std::fs::Permissions::from_mode(0o755))?;
        config.prepare_dirs().await?;
        for path in [&config.data_dir, &config.cache_dir] {
            assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o700);
        }
        Ok(())
    }
}

//! Avatar thumbnails, downloaded in the background and cached on disk.
//!
//! Only file paths travel to the UI; image bytes are never kept in memory
//! after writing them. The SDK's own media cache is bypassed so thumbnails
//! are not stored twice.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use matrix_sdk::{
    Client,
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{OwnedMxcUri, UInt, events::room::MediaSource, media::Method},
};
use tokio::sync::Semaphore;

use crate::{Event, backend::EventSink};

/// Parallel downloads; avatars are small, this mostly bounds memory.
const MAX_PARALLEL_DOWNLOADS: usize = 4;
/// Thumbnail edge length in pixels (enough for list avatars on 2x displays).
const THUMBNAIL_SIZE: u32 = 96;
/// Image formats we can name; the extension lets the UI decoder pick the codec.
const EXTENSIONS: [&str; 4] = ["png", "jpg", "webp", "gif"];

/// Loads avatars for one logged-in client.
#[derive(Clone)]
pub(crate) struct Avatars {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    client: Client,
    events: EventSink,
    in_flight: Mutex<HashSet<String>>,
    /// Avatars known to be on disk: room updates ask for the same few
    /// hundred URIs again and again, which would cost several `stat` calls each.
    on_disk: Mutex<HashMap<String, PathBuf>>,
    permits: Semaphore,
}

impl Avatars {
    pub(crate) fn new(dir: PathBuf, client: Client, events: EventSink) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                client,
                events,
                in_flight: Mutex::new(HashSet::new()),
                on_disk: Mutex::new(HashMap::new()),
                permits: Semaphore::new(MAX_PARALLEL_DOWNLOADS),
            }),
        }
    }

    /// Returns the cached file for `mxc_uri` if present; otherwise starts a
    /// background download that ends with [`Event::AvatarLoaded`].
    pub(crate) async fn get(&self, mxc_uri: &str) -> Option<PathBuf> {
        if let Some(path) = self
            .inner
            .on_disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(mxc_uri)
        {
            return Some(path.clone());
        }
        if let Some(path) = cached_path(&self.inner.dir, mxc_uri).await {
            self.remember(mxc_uri, &path);
            return Some(path);
        }
        let first = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(mxc_uri.to_owned());
        if first {
            let this = self.clone();
            let mxc_uri = mxc_uri.to_owned();
            tokio::spawn(async move {
                match this.download(&mxc_uri).await {
                    Ok(path) => {
                        this.remember(&mxc_uri, &path);
                        this.inner.events.emit(Event::AvatarLoaded {
                            mxc_uri: mxc_uri.clone(),
                            path,
                        });
                    }
                    // Avatars are cosmetic: log, no user-facing error.
                    Err(error) => tracing::debug!(%error, "avatar download failed"),
                }
                this.inner
                    .in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&mxc_uri);
            });
        }
        None
    }

    fn remember(&self, mxc_uri: &str, path: &Path) {
        self.inner
            .on_disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(mxc_uri.to_owned(), path.to_path_buf());
    }

    async fn download(&self, mxc_uri: &str) -> Result<PathBuf, crate::CoreError> {
        let _permit = self.inner.permits.acquire().await.ok();
        let size = UInt::from(THUMBNAIL_SIZE);
        let mut settings = MediaThumbnailSettings::new(size, size);
        settings.method = Method::Crop;
        let request = MediaRequestParameters {
            source: MediaSource::Plain(OwnedMxcUri::from(mxc_uri)),
            format: MediaFormat::Thumbnail(settings),
        };
        let bytes = self
            .inner
            .client
            .media()
            .get_media_content(&request, false)
            .await?;
        let extension =
            sniff_extension(&bytes).ok_or_else(|| std::io::Error::other("unknown image format"))?;
        tokio::fs::create_dir_all(&self.inner.dir).await?;
        let path = self
            .inner
            .dir
            .join(format!("{}.{extension}", file_stem(mxc_uri)));
        let temp = path.with_extension("part");
        tokio::fs::write(&temp, &bytes).await?;
        tokio::fs::rename(&temp, &path).await?;
        Ok(path)
    }
}

async fn cached_path(dir: &Path, mxc_uri: &str) -> Option<PathBuf> {
    let stem = file_stem(mxc_uri);
    for extension in EXTENSIONS {
        let path = dir.join(format!("{stem}.{extension}"));
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Some(path);
        }
    }
    None
}

/// File-system-safe, collision-resistant name for an `mxc://server/id` URI.
fn file_stem(mxc_uri: &str) -> String {
    let rest = mxc_uri.strip_prefix("mxc://").unwrap_or(mxc_uri);
    rest.chars()
        .take(200)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn sniff_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"GIF8") {
        Some("gif")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_stem_is_safe() {
        assert_eq!(
            file_stem("mxc://example.org/AbC-12_x"),
            "example.org_AbC-12_x"
        );
        assert_eq!(file_stem("mxc://evil/../../etc"), "evil_.._.._etc");
        assert!(!file_stem("mxc://a/b\\c:d").contains(['/', '\\', ':']));
    }

    #[test]
    fn sniffs_common_formats() {
        assert_eq!(sniff_extension(b"\x89PNG\r\n"), Some("png"));
        assert_eq!(sniff_extension(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff_extension(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(sniff_extension(b"GIF89a"), Some("gif"));
        assert_eq!(sniff_extension(b"<svg"), None);
    }

    #[tokio::test]
    async fn finds_cached_file_with_any_extension() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(cached_path(dir.path(), "mxc://s/id").await, None);
        let path = dir.path().join("s_id.jpg");
        tokio::fs::write(&path, b"x").await?;
        assert_eq!(cached_path(dir.path(), "mxc://s/id").await, Some(path));
        Ok(())
    }
}

//! Media messages: reading their details, thumbnails, downloads and uploads.
//!
//! Only file paths travel to the UI. Images are decoded here down to
//! thumbnail size (and to at most [`VIEW_SIZE`] for the viewer), never kept
//! in memory afterwards, and written to `<cache>/media/`. Encrypted media is
//! decrypted (and encrypted when sending) by the SDK's media API.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::SystemTime,
};

use matrix_sdk::{
    Client,
    attachment::{
        AttachmentInfo, BaseAudioInfo, BaseFileInfo, BaseImageInfo, BaseVideoInfo, Thumbnail,
    },
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{
        UInt,
        events::room::{MediaSource, message::MessageType},
        media::Method,
    },
};
use matrix_sdk_ui::timeline::{AttachmentConfig, MsgLikeKind, TimelineItemContent};
use tokio::sync::Semaphore;

use crate::{CoreError, Event, MediaInfo, MediaKind, Text, UserError, backend::EventSink};

/// Longest edge of the thumbnails shown in bubbles.
pub(crate) const THUMBNAIL_SIZE: u32 = 360;
/// Longest edge of the image shown in the viewer.
pub(crate) const VIEW_SIZE: u32 = 2560;
/// Largest file the app sends (the server may allow less).
pub(crate) const MAX_UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
/// Parallel thumbnail downloads (bounds memory: each holds one image).
const MAX_PARALLEL: usize = 3;
/// Cache budget for downloaded files and thumbnails.
pub(crate) const CACHE_LIMIT_BYTES: u64 = 500 * 1024 * 1024;

/// Plain details of a media message plus what is needed to fetch it.
#[derive(Debug, Clone)]
pub(crate) struct MediaRequest {
    pub info: MediaInfo,
    pub body: Text,
    pub source: MediaSource,
    pub thumbnail_source: Option<MediaSource>,
}

/// `mxc://` URI of a media source (also for encrypted files).
pub(crate) fn source_uri(source: &MediaSource) -> String {
    match source {
        MediaSource::Plain(uri) => uri.to_string(),
        MediaSource::Encrypted(file) => file.url.to_string(),
    }
}

fn uint(value: Option<UInt>) -> Option<u64> {
    value.map(u64::from)
}

fn small(value: Option<UInt>) -> Option<u32> {
    value.and_then(|v| u32::try_from(u64::from(v)).ok())
}

fn millis(duration: Option<std::time::Duration>) -> Option<u64> {
    duration.and_then(|d| u64::try_from(d.as_millis()).ok())
}

/// Reads the media details of a message type; `None` for text and the like.
// One arm per media type, each short.
#[allow(clippy::too_many_lines)]
pub(crate) fn from_message_type(message_type: &MessageType) -> Option<MediaRequest> {
    let caption = |text: Option<&str>| text.map(|text| Text::new(text.to_owned()));
    Some(match message_type {
        MessageType::Image(image) => {
            let info = image.info.as_deref();
            MediaRequest {
                body: Text::new(image.body.clone()),
                thumbnail_source: info.and_then(|i| i.thumbnail_source.clone()),
                info: MediaInfo {
                    kind: MediaKind::Image,
                    file_name: image.filename().to_owned(),
                    caption: caption(image.caption()),
                    mime: info.and_then(|i| i.mimetype.clone()),
                    size: info.and_then(|i| uint(i.size)),
                    width: info.and_then(|i| small(i.width)),
                    height: info.and_then(|i| small(i.height)),
                    duration_ms: None,
                    waveform: Vec::new(),
                    source: source_uri(&image.source),
                    upload_progress: None,
                },
                source: image.source.clone(),
            }
        }
        MessageType::Video(video) => {
            let info = video.info.as_deref();
            MediaRequest {
                body: Text::new(video.body.clone()),
                thumbnail_source: info.and_then(|i| i.thumbnail_source.clone()),
                info: MediaInfo {
                    kind: MediaKind::Video,
                    file_name: video.filename().to_owned(),
                    caption: caption(video.caption()),
                    mime: info.and_then(|i| i.mimetype.clone()),
                    size: info.and_then(|i| uint(i.size)),
                    width: info.and_then(|i| small(i.width)),
                    height: info.and_then(|i| small(i.height)),
                    duration_ms: info.and_then(|i| millis(i.duration)),
                    waveform: Vec::new(),
                    source: source_uri(&video.source),
                    upload_progress: None,
                },
                source: video.source.clone(),
            }
        }
        MessageType::Audio(audio) => {
            let info = audio.info.as_deref();
            let voice = audio.voice.is_some();
            let details = audio.audio.as_ref();
            let duration = details
                .map(|d| d.duration)
                .or_else(|| info.and_then(|i| i.duration));
            MediaRequest {
                body: Text::new(audio.body.clone()),
                thumbnail_source: None,
                info: MediaInfo {
                    kind: if voice {
                        MediaKind::Voice
                    } else {
                        MediaKind::Audio
                    },
                    file_name: audio.filename().to_owned(),
                    caption: if voice {
                        None
                    } else {
                        caption(audio.caption())
                    },
                    mime: info.and_then(|i| i.mimetype.clone()),
                    size: info.and_then(|i| uint(i.size)),
                    width: None,
                    height: None,
                    duration_ms: millis(duration),
                    waveform: details
                        .map(|d| {
                            d.waveform
                                .iter()
                                .map(|a| amplitude_to_byte(u64::from(a.get())))
                                .collect()
                        })
                        .unwrap_or_default(),
                    source: source_uri(&audio.source),
                    upload_progress: None,
                },
                source: audio.source.clone(),
            }
        }
        MessageType::File(file) => {
            let info = file.info.as_deref();
            MediaRequest {
                body: Text::new(file.body.clone()),
                thumbnail_source: None,
                info: MediaInfo {
                    kind: MediaKind::File,
                    file_name: file.filename().to_owned(),
                    caption: caption(file.caption()),
                    mime: info.and_then(|i| i.mimetype.clone()),
                    size: info.and_then(|i| uint(i.size)),
                    width: None,
                    height: None,
                    duration_ms: None,
                    waveform: Vec::new(),
                    source: source_uri(&file.source),
                    upload_progress: None,
                },
                source: file.source.clone(),
            }
        }
        _ => return None,
    })
}

/// MSC3246 amplitudes run 0 to 1024; the UI uses one byte per bar.
// The value is clamped first, so the cast cannot truncate.
#[allow(clippy::cast_possible_truncation)]
fn amplitude_to_byte(amplitude: u64) -> u8 {
    (amplitude.min(1024) * 255 / 1024) as u8
}

/// The media request of a timeline item's content, if it is a media message
/// or a sticker.
pub(crate) fn from_content(content: &TimelineItemContent) -> Option<MediaRequest> {
    let TimelineItemContent::MsgLike(msg_like) = content else {
        return None;
    };
    match &msg_like.kind {
        MsgLikeKind::Message(message) => from_message_type(message.msgtype()),
        MsgLikeKind::Sticker(sticker) => {
            let content = sticker.content();
            let source = sticker_source(content);
            Some(MediaRequest {
                body: Text::new(content.body.clone()),
                thumbnail_source: None,
                info: MediaInfo {
                    kind: MediaKind::Sticker,
                    file_name: content.body.clone(),
                    caption: None,
                    mime: content.info.mimetype.clone(),
                    size: uint(content.info.size),
                    width: small(content.info.width),
                    height: small(content.info.height),
                    duration_ms: None,
                    waveform: Vec::new(),
                    source: source_uri(&source),
                    upload_progress: None,
                },
                source,
            })
        }
        _ => None,
    }
}

fn sticker_source(content: &matrix_sdk::ruma::events::sticker::StickerEventContent) -> MediaSource {
    match &content.source {
        matrix_sdk::ruma::events::sticker::StickerMediaSource::Plain(uri) => {
            MediaSource::Plain(uri.clone())
        }
        matrix_sdk::ruma::events::sticker::StickerMediaSource::Encrypted(file) => {
            MediaSource::Encrypted(file.clone())
        }
        _ => MediaSource::Plain(matrix_sdk::ruma::OwnedMxcUri::from("mxc://invalid/none")),
    }
}

/// File-system-safe name for an `mxc://server/id` URI.
pub(crate) fn file_stem(mxc_uri: &str) -> String {
    let rest = mxc_uri.strip_prefix("mxc://").unwrap_or(mxc_uri);
    rest.chars()
        .take(160)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A file name that is safe to create inside a directory we choose.
pub(crate) fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows drops trailing dots and spaces, which could turn "a.exe." into
    // "a.exe" behind our back.
    let cleaned = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' ']);
    if cleaned.is_empty() {
        return "file".to_owned();
    }
    let name: String = cleaned.chars().take(120).collect();
    // Reserved device names on Windows, also with an extension ("nul.txt").
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.chars().count() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem
            .chars()
            .nth(3)
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³')));
    if reserved { format!("_{name}") } else { name }
}

/// Result of shrinking an image.
pub(crate) struct Shrunk {
    pub data: Vec<u8>,
    pub extension: &'static str,
    pub width: u32,
    pub height: u32,
    /// Size of the original image.
    pub original: (u32, u32),
}

/// Decodes `bytes`, scales the image down to at most `max` pixels on the
/// longest edge (never up) and encodes it as JPEG, or PNG if it has
/// transparency. Blocking and CPU-bound: call from `spawn_blocking`.
pub(crate) fn shrink_image(bytes: &[u8], max: u32) -> Result<Shrunk, CoreError> {
    let decoded = image::load_from_memory(bytes).map_err(|error| {
        tracing::debug!(%error, "image could not be decoded");
        CoreError::User(UserError::MediaFailed)
    })?;
    let original = (decoded.width(), decoded.height());
    let scaled = if original.0.max(original.1) > max {
        decoded.thumbnail(max, max)
    } else {
        decoded
    };
    let (width, height) = (scaled.width(), scaled.height());
    let mut data = Vec::new();
    let extension = if scaled.color().has_alpha() {
        scaled
            .write_to(
                &mut std::io::Cursor::new(&mut data),
                image::ImageFormat::Png,
            )
            .map_err(|_| UserError::MediaFailed)?;
        "png"
    } else {
        let rgb = scaled.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 82)
            .encode_image(&rgb)
            .map_err(|_| UserError::MediaFailed)?;
        "jpg"
    };
    Ok(Shrunk {
        data,
        extension,
        width,
        height,
        original,
    })
}

/// Finds a cached file `<stem>.<ext>` for the extensions we write.
async fn cached(dir: &Path, stem: &str) -> Option<PathBuf> {
    for extension in ["jpg", "png"] {
        let path = dir.join(format!("{stem}.{extension}"));
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Some(path);
        }
    }
    None
}

async fn write_atomic(path: PathBuf, data: Vec<u8>) -> Result<PathBuf, CoreError> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write as _;

        let parent = path.parent().ok_or(UserError::MediaFailed)?;
        std::fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(&data)?;
        temp.persist(&path).map_err(|error| error.error)?;
        Ok(path)
    })
    .await
    .map_err(|_| UserError::MediaFailed)?
}

/// Downloads thumbnails and files of one logged-in client into `<cache>/media`.
#[derive(Clone)]
pub(crate) struct MediaStore {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    client: Client,
    events: EventSink,
    in_flight: Mutex<HashSet<String>>,
    permits: Semaphore,
}

impl MediaStore {
    pub(crate) fn new(dir: PathBuf, client: Client, events: EventSink) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                client,
                events,
                in_flight: Mutex::new(HashSet::new()),
                permits: Semaphore::new(MAX_PARALLEL),
            }),
        }
    }

    fn thumb_dir(&self) -> PathBuf {
        self.inner.dir.join("thumbs")
    }

    fn view_dir(&self) -> PathBuf {
        self.inner.dir.join("view")
    }

    fn file_dir(&self, source: &MediaSource) -> PathBuf {
        self.inner
            .dir
            .join("files")
            .join(file_stem(&source_uri(source)))
    }

    /// Announces the thumbnail of an image or video message: right away from
    /// the cache, otherwise after a background download. Does nothing for
    /// other kinds of media.
    pub(crate) async fn announce_thumbnail(&self, request: &MediaRequest) {
        if !matches!(
            request.info.kind,
            MediaKind::Image | MediaKind::Video | MediaKind::Sticker
        ) {
            return;
        }
        let key = request.info.source.clone();
        if let Some(path) = cached(&self.thumb_dir(), &file_stem(&key)).await {
            self.inner
                .events
                .emit(Event::MediaThumbnail { source: key, path });
            return;
        }
        // Videos need a thumbnail source; for images the file itself will do.
        if request.info.kind == MediaKind::Video && request.thumbnail_source.is_none() {
            return;
        }
        let first = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone());
        if !first {
            return;
        }
        let this = self.clone();
        let request = request.clone();
        tokio::spawn(async move {
            match this.make_thumbnail(&request).await {
                Ok(path) => {
                    this.inner.events.emit(Event::MediaThumbnail {
                        source: key.clone(),
                        path,
                    });
                }
                Err(error) => tracing::debug!(%error, "thumbnail failed"),
            }
            this.inner
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
        });
    }

    async fn make_thumbnail(&self, request: &MediaRequest) -> Result<PathBuf, CoreError> {
        let _permit = self.inner.permits.acquire().await.ok();
        let media = self.inner.client.media();
        let bytes = if let Some(source) = &request.thumbnail_source {
            media
                .get_media_content(
                    &MediaRequestParameters {
                        source: source.clone(),
                        format: MediaFormat::File,
                    },
                    false,
                )
                .await?
        } else {
            let mut size =
                MediaThumbnailSettings::new(UInt::from(THUMBNAIL_SIZE), UInt::from(THUMBNAIL_SIZE));
            size.method = Method::Scale;
            let thumbnail = MediaRequestParameters {
                source: request.source.clone(),
                format: MediaFormat::Thumbnail(size),
            };
            // Encrypted media has no server-side thumbnails; the SDK fails
            // for it, so fall back to the full file.
            match media.get_media_content(&thumbnail, false).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    media
                        .get_media_content(
                            &MediaRequestParameters {
                                source: request.source.clone(),
                                format: MediaFormat::File,
                            },
                            false,
                        )
                        .await?
                }
            }
        };
        let shrunk = tokio::task::spawn_blocking(move || shrink_image(&bytes, THUMBNAIL_SIZE))
            .await
            .map_err(|_| UserError::MediaFailed)??;
        let path = self.thumb_dir().join(format!(
            "{}.{}",
            file_stem(&request.info.source),
            shrunk.extension
        ));
        write_atomic(path, shrunk.data).await
    }

    /// Makes the file of a media message available locally (see
    /// [`crate::MediaPurpose`] for the variants of the result).
    pub(crate) async fn fetch(
        &self,
        request: &MediaRequest,
        view: bool,
    ) -> Result<PathBuf, CoreError> {
        if view {
            return self.fetch_view(request).await;
        }
        let name = safe_file_name(&request.info.file_name);
        let path = self.file_dir(&request.source).join(&name);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(path);
        }
        let bytes = self.download_file(&request.source).await?;
        write_atomic(path, bytes).await
    }

    async fn download_file(&self, source: &MediaSource) -> Result<Vec<u8>, CoreError> {
        let _permit = self.inner.permits.acquire().await.ok();
        Ok(self
            .inner
            .client
            .media()
            .get_media_content(
                &MediaRequestParameters {
                    source: source.clone(),
                    format: MediaFormat::File,
                },
                true,
            )
            .await?)
    }

    async fn fetch_view(&self, request: &MediaRequest) -> Result<PathBuf, CoreError> {
        let stem = file_stem(&request.info.source);
        if let Some(path) = cached(&self.view_dir(), &stem).await {
            return Ok(path);
        }
        let bytes = self.download_file(&request.source).await?;
        let shrunk = tokio::task::spawn_blocking(move || shrink_image(&bytes, VIEW_SIZE))
            .await
            .map_err(|_| UserError::MediaFailed)??;
        let path = self.view_dir().join(format!("{stem}.{}", shrunk.extension));
        write_atomic(path, shrunk.data).await
    }

    /// Deletes the oldest cached files until the cache fits its budget.
    pub(crate) async fn trim(&self) {
        let dir = self.inner.dir.clone();
        let _ = tokio::task::spawn_blocking(move || trim_dir(&dir, CACHE_LIMIT_BYTES)).await;
    }
}

/// Deletes the least recently modified files below `dir` until at most
/// `limit` bytes remain. Returns the number of deleted files.
pub(crate) fn trim_dir(dir: &Path, limit: u64) -> usize {
    fn walk(dir: &Path, files: &mut Vec<(SystemTime, u64, PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => walk(&path, files),
                Ok(meta) => files.push((
                    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    meta.len(),
                    path,
                )),
                Err(_) => {}
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, &mut files);
    let mut total: u64 = files.iter().map(|(_, size, _)| size).sum();
    files.sort();
    let mut removed = 0;
    for (_, size, path) in files {
        if total <= limit {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
            removed += 1;
        }
    }
    removed
}

// ---- sending ----

/// MIME type from a file extension (the few types that matter for the UI).
pub(crate) fn mime_for_path(path: &Path) -> mime::Mime {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let text = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" | "aac" => "audio/aac",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    };
    text.parse().unwrap_or(mime::APPLICATION_OCTET_STREAM)
}

/// A file ready to be handed to the SDK.
pub(crate) struct PreparedFile {
    pub file_name: String,
    pub data: Vec<u8>,
    pub mime: mime::Mime,
    pub config: AttachmentConfig,
}

/// Reads `path` and builds the attachment details: size, image dimensions and
/// a thumbnail for images. Blocking: call from `spawn_blocking`.
pub(crate) fn prepare_file(path: &Path) -> Result<PreparedFile, CoreError> {
    let meta = std::fs::metadata(path).map_err(|_| UserError::FileUnreadable)?;
    if !meta.is_file() || meta.len() > MAX_UPLOAD_BYTES {
        return Err(UserError::FileUnreadable.into());
    }
    let data = std::fs::read(path).map_err(|_| UserError::FileUnreadable)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| "file".to_owned(), safe_file_name);
    let mime = mime_for_path(path);
    let size = UInt::try_from(data.len() as u64).ok();
    let mut config = AttachmentConfig::default();
    match mime.type_() {
        mime::IMAGE => {
            let mut info = BaseImageInfo {
                size,
                is_animated: Some(mime.subtype() == mime::GIF),
                ..BaseImageInfo::default()
            };
            // SVG and other formats we cannot decode go out without a thumbnail.
            if let Ok(shrunk) = shrink_image(&data, THUMBNAIL_SIZE) {
                info.width = Some(UInt::from(shrunk.original.0));
                info.height = Some(UInt::from(shrunk.original.1));
                let content_type = if shrunk.extension == "png" {
                    mime::IMAGE_PNG
                } else {
                    mime::IMAGE_JPEG
                };
                config.thumbnail = Some(Thumbnail {
                    size: UInt::try_from(shrunk.data.len() as u64).unwrap_or_default(),
                    width: UInt::from(shrunk.width),
                    height: UInt::from(shrunk.height),
                    data: shrunk.data,
                    content_type,
                });
            }
            config.info = Some(AttachmentInfo::Image(info));
        }
        mime::VIDEO => {
            config.info = Some(AttachmentInfo::Video(BaseVideoInfo {
                size,
                ..BaseVideoInfo::default()
            }));
        }
        mime::AUDIO => {
            config.info = Some(AttachmentInfo::Audio(BaseAudioInfo {
                size,
                ..BaseAudioInfo::default()
            }));
        }
        _ => config.info = Some(AttachmentInfo::File(BaseFileInfo { size })),
    }
    Ok(PreparedFile {
        file_name,
        data,
        mime,
        config,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, alpha: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let image = if alpha {
            image::DynamicImage::new_rgba8(width, height)
        } else {
            image::DynamicImage::new_rgb8(width, height)
        };
        image
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap_or_default();
        out
    }

    #[test]
    fn shrinks_large_images_and_keeps_small_ones() -> Result<(), CoreError> {
        let big = shrink_image(&png(1200, 600, false), 360)?;
        assert_eq!((big.width, big.height), (360, 180));
        assert_eq!(big.original, (1200, 600));
        assert_eq!(big.extension, "jpg");
        let small = shrink_image(&png(100, 50, true), 360)?;
        assert_eq!((small.width, small.height), (100, 50));
        assert_eq!(small.extension, "png");
        // The result decodes again.
        assert!(image::load_from_memory(&big.data).is_ok());
        Ok(())
    }

    #[test]
    fn broken_images_fail_cleanly() {
        assert!(shrink_image(b"not an image", 360).is_err());
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("a:b*c.txt"), "a_b_c.txt");
        assert_eq!(safe_file_name("  "), "file");
        assert_eq!(safe_file_name(".hidden"), "hidden");
        assert_eq!(safe_file_name("C:\\dir\\report.pdf"), "report.pdf");
        assert_eq!(safe_file_name("invoice.exe. . "), "invoice.exe");
        assert_eq!(safe_file_name("NUL.txt"), "_NUL.txt");
        assert_eq!(safe_file_name("com1"), "_com1");
        assert_eq!(safe_file_name("lpt9.log"), "_lpt9.log");
        assert_eq!(safe_file_name("console.txt"), "console.txt");
        assert_eq!(safe_file_name("com10"), "com10");
    }

    #[test]
    fn mime_by_extension() {
        assert_eq!(
            mime_for_path(Path::new("a/b.JPG")).to_string(),
            "image/jpeg"
        );
        assert_eq!(mime_for_path(Path::new("clip.mp4")).type_(), mime::VIDEO);
        assert_eq!(
            mime_for_path(Path::new("noext")),
            mime::APPLICATION_OCTET_STREAM
        );
    }

    #[test]
    fn amplitudes_scale_to_bytes() {
        assert_eq!(amplitude_to_byte(0), 0);
        assert_eq!(amplitude_to_byte(1024), 255);
        assert_eq!(amplitude_to_byte(5000), 255);
    }

    #[test]
    fn cache_trimming_removes_oldest_first() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old.bin");
        let new = dir.path().join("sub").join("new.bin");
        std::fs::create_dir_all(dir.path().join("sub"))?;
        std::fs::write(&old, vec![0u8; 600])?;
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&new, vec![0u8; 600])?;
        assert_eq!(trim_dir(dir.path(), 1000), 1);
        assert!(!old.exists());
        assert!(new.exists());
        assert_eq!(trim_dir(dir.path(), 1000), 0);
        Ok(())
    }

    #[test]
    fn prepares_an_image_with_thumbnail() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("pic.png");
        std::fs::write(&path, png(800, 400, false))?;
        let prepared = prepare_file(&path)?;
        assert_eq!(prepared.file_name, "pic.png");
        assert_eq!(prepared.mime, mime::IMAGE_PNG);
        let thumbnail = prepared.config.thumbnail.ok_or("no thumbnail")?;
        assert_eq!(u64::from(thumbnail.width), 360);
        let Some(AttachmentInfo::Image(info)) = prepared.config.info else {
            return Err("no image info".into());
        };
        assert_eq!(info.width.map(u64::from), Some(800));
        Ok(())
    }
}

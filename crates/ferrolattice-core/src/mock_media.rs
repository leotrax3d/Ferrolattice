//! Mock data for media, reactions, replies, edits and voice messages (child
//! module of `mock`): generated pictures in a temp directory, simulated
//! recording and playback. Nothing here touches the network or the keyring.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    Command, DAY_MS, Event, ListDiff, Mock, SendState, TimelineItem, TimelineItemKind, me, now_ms,
};
use crate::{
    MediaInfo, MediaKind, MediaPurpose, MessageContent, MessageItem, Reaction, ReplyPreview, Text,
    UserRef, VoiceState,
};

/// `(source, width, height)` of the generated pictures.
pub(super) const IMAGES: [(&str, u32, u32); 4] = [
    ("mxc://mock/img0", 1200, 800),
    ("mxc://mock/img1", 1600, 900),
    ("mxc://mock/img2", 800, 1200),
    ("mxc://mock/img3", 1000, 1000),
];
/// Source of the generated video message: a tiny synthetic H.264/AAC clip (4 s,
/// 320 x 180, 85 KB) the built-in player can play in mock mode.
const VIDEO_SOURCE: &str = "mxc://mock/video0";
const VIDEO_CLIP: &[u8] = include_bytes!("../assets/mock-clip.mp4");
const VOICE_SOURCES: usize = 3;
const FILES: [(&str, &str, u64); 3] = [
    ("Quarterly report.pdf", "application/pdf", 2_457_600),
    ("holiday-photos.zip", "application/zip", 48_234_496),
    ("notes.txt", "text/plain", 1_843),
];

/// Generated files, created on first use and removed at the end. They live
/// in a fresh private temp folder (random name, mode 0700), never in a
/// predictable path in the shared temp directory.
#[derive(Default)]
pub(super) struct Files {
    dir: Option<tempfile::TempDir>,
}

impl Files {
    fn dir(&mut self) -> &Path {
        if self.dir.is_none() {
            self.dir = tempfile::Builder::new()
                .prefix("ferrolattice-mock-")
                .tempdir()
                .ok();
        }
        // An unusable temp folder only costs the mock its pictures.
        self.dir
            .as_ref()
            .map_or_else(|| Path::new("/nonexistent"), tempfile::TempDir::path)
    }

    pub(super) fn cleanup(&mut self) {
        self.dir = None;
    }

    /// Writes (once) and returns `(thumbnail, full)` of picture `n`.
    fn image(&mut self, n: usize) -> Option<(PathBuf, PathBuf)> {
        let (_, width, height) = *IMAGES.get(n)?;
        let dir = self.dir().to_owned();
        let full = dir.join(format!("img{n}.png"));
        let thumb = dir.join(format!("img{n}.thumb.jpg"));
        if !full.exists() {
            let picture = picture(n, width, height);
            picture.save(&full).ok()?;
            picture
                .thumbnail(crate::media::THUMBNAIL_SIZE, crate::media::THUMBNAIL_SIZE)
                .to_rgb8()
                .save(&thumb)
                .ok()?;
        }
        Some((thumb, full))
    }

    /// Writes (once) and returns the generated avatar picture `seed`.
    pub(super) fn face(&mut self, seed: u64) -> Option<PathBuf> {
        let path = self.dir().join(format!("face{seed:x}.png"));
        if !path.exists() {
            face(seed).save(&path).ok()?;
        }
        Some(path)
    }

    fn clip(&mut self) -> Option<PathBuf> {
        let path = self.dir().join("clip.mp4");
        if !path.exists() {
            std::fs::write(&path, VIDEO_CLIP).ok()?;
        }
        Some(path)
    }

    fn file(&mut self, name: &str, text: &str) -> Option<PathBuf> {
        let path = self.dir().join(name);
        if !path.exists() {
            std::fs::write(&path, text).ok()?;
        }
        Some(path)
    }
}

/// A colorful, non-trivial picture so zooming and thumbnails are visible.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn picture(n: usize, width: u32, height: u32) -> image::DynamicImage {
    let hue = n as f32 * 70.0 + 20.0;
    let mut buffer = image::RgbImage::new(width, height);
    let (cx, cy) = (width as f32 * 0.62, height as f32 * 0.4);
    let radius = width.min(height) as f32 * 0.22;
    for (x, y, pixel) in buffer.enumerate_pixels_mut() {
        let u = x as f32 / width as f32;
        let v = y as f32 / height as f32;
        let channel = |offset: f32| {
            let value = 0.5 + 0.5 * ((hue + offset) / 57.0 + u * 2.0 + v * 3.0).sin();
            (60.0 + value * 170.0) as u8
        };
        let mut rgb = [channel(0.0), channel(120.0), channel(240.0)];
        let (dx, dy) = (x as f32 - cx, y as f32 - cy);
        if dx * dx + dy * dy < radius * radius {
            rgb = [250, 244, 228];
        }
        if (x + y) / 24 % 9 == 0 {
            rgb = rgb.map(|c| c.saturating_sub(28));
        }
        *pixel = image::Rgb(rgb);
    }
    image::DynamicImage::ImageRgb8(buffer)
}

/// A simple non-photographic avatar: a colored square with one shape in a
/// lighter tone (circle, diamond, triangle, stripes or a ring), by `seed`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub(super) fn face(seed: u64) -> image::RgbImage {
    const SIZE: u32 = 96;
    let hue = (seed % 360) as f32;
    let tone = |offset: f32, light: f32| {
        let angle = (hue + offset).to_radians();
        let channel = |shift: f32| {
            let v = 0.5 + 0.5 * (angle + shift).sin();
            (light * 255.0 * (0.45 + 0.55 * v)) as u8
        };
        image::Rgb([channel(0.0), channel(2.1), channel(4.2)])
    };
    let background = tone(0.0, 0.62);
    let accent = tone(150.0, 1.0);
    let shape = (seed / 360) % 5;
    let mut buffer = image::RgbImage::from_pixel(SIZE, SIZE, background);
    let half = SIZE as f32 / 2.0;
    for (x, y, pixel) in buffer.enumerate_pixels_mut() {
        let (dx, dy) = (x as f32 - half, y as f32 - half);
        let inside = match shape {
            0 => dx * dx + dy * dy < 26.0 * 26.0,
            1 => dx.abs() + dy.abs() < 32.0,
            2 => dy > -24.0 && dy < 26.0 && dx.abs() < (dy + 24.0) * 0.6,
            3 => (x / 12) % 2 == 0,
            _ => {
                let d = (dx * dx + dy * dy).sqrt();
                d > 16.0 && d < 30.0
            }
        };
        if inside {
            *pixel = accent;
        }
    }
    buffer
}

/// Loudness bars for a fake voice message.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn fake_waveform(seed: usize) -> Vec<u8> {
    (0..64)
        .map(|i| {
            let t = i as f32;
            let wave = (t * 0.45 + seed as f32).sin() * 0.5 + (t * 1.7).sin() * 0.3 + 0.7;
            (wave.clamp(0.08, 1.0) * 255.0) as u8
        })
        .collect()
}

pub(super) fn media_info(kind: MediaKind, name: &str, source: &str) -> MediaInfo {
    MediaInfo {
        kind,
        file_name: name.to_owned(),
        caption: None,
        mime: None,
        size: None,
        width: None,
        height: None,
        duration_ms: None,
        waveform: Vec::new(),
        source: source.to_owned(),
        upload_progress: None,
    }
}

/// Content of a generated media message for message number `i`, or `None`.
pub(super) fn sample_content(i: usize) -> Option<MessageContent> {
    let kind = match i % 61 {
        7 => 0,
        19 => 1,
        31 => 2,
        43 => 3,
        53 => 4,
        _ => return None,
    };
    Some(match kind {
        0 | 1 => {
            let n = (i / 61 + kind) % IMAGES.len();
            let (source, width, height) = IMAGES[n];
            let mut info = media_info(MediaKind::Image, &format!("photo-{n}.png"), source);
            info.width = Some(width);
            info.height = Some(height);
            info.mime = Some("image/png".to_owned());
            if kind == 1 {
                info.caption = Some(Text::new("Look at this view"));
            }
            MessageContent::Media {
                body: info
                    .caption
                    .clone()
                    .unwrap_or_else(|| Text::new(info.file_name.clone())),
                info,
            }
        }
        2 => {
            let (name, mime, size) = FILES[i / 61 % FILES.len()];
            let mut info = media_info(
                MediaKind::File,
                name,
                &format!("mxc://mock/file{}", i / 61 % FILES.len()),
            );
            info.size = Some(size);
            info.mime = Some(mime.to_owned());
            MessageContent::Media {
                body: Text::new(name),
                info,
            }
        }
        3 => {
            let n = i / 61 % VOICE_SOURCES;
            let mut info = media_info(
                MediaKind::Voice,
                "Voice message.ogg",
                &format!("mxc://mock/voice{n}"),
            );
            info.duration_ms = Some(4_000 + n as u64 * 7_000);
            info.waveform = fake_waveform(n);
            MessageContent::Media {
                body: Text::new("Voice message.ogg"),
                info,
            }
        }
        _ => {
            let mut info = media_info(MediaKind::Video, "clip.mp4", VIDEO_SOURCE);
            info.width = Some(1280);
            info.height = Some(720);
            info.mime = Some("video/mp4".to_owned());
            info.duration_ms = Some(4_000);
            info.size = Some(VIDEO_CLIP.len() as u64);
            MessageContent::Media {
                body: Text::new("clip.mp4"),
                info,
            }
        }
    })
}

/// Reactions of generated message `i`.
pub(super) fn sample_reactions(i: usize) -> Vec<Reaction> {
    let reaction = |key: &str, count, own| Reaction {
        key: key.to_owned(),
        count,
        own,
    };
    match i % 11 {
        3 => vec![reaction("👍", 2, false)],
        6 => vec![reaction("❤️", 1, true), reaction("😂", 3, false)],
        9 => vec![reaction("🎉", 5, false), reaction("👍", 1, true)],
        _ => Vec::new(),
    }
}

/// A reply preview for generated message `i`, quoting message `i - 3`.
pub(super) fn sample_reply(i: usize, quoted: Option<(UserRef, String)>) -> Option<ReplyPreview> {
    if i % 13 != 5 || i < 3 {
        return None;
    }
    let (sender, body) = quoted?;
    Some(ReplyPreview {
        event_id: format!("$ev{}", i - 3),
        sender: Some(sender),
        body: Text::new(body.chars().take(120).collect::<String>()),
        media: None,
    })
}

/// Simulated recording / playback state.
#[derive(Default)]
pub(super) struct Voice {
    recording: Option<Instant>,
    last_tick: Option<Instant>,
    playing: Option<Playing>,
}

struct Playing {
    item_id: String,
    started: Instant,
    from_ms: u64,
    speed: f32,
    duration_ms: u64,
    paused: bool,
    paused_at: u64,
}

impl Playing {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn position(&self) -> u64 {
        if self.paused {
            self.paused_at
        } else {
            self.from_ms + (self.started.elapsed().as_millis() as f32 * self.speed) as u64
        }
    }
}

impl Mock<'_> {
    /// Announces the generated thumbnails once, so every picture shows.
    pub(super) fn emit_thumbnails(&mut self) {
        for (n, (source, _, _)) in IMAGES.iter().enumerate() {
            if let Some((thumb, _)) = self.files.image(n) {
                self.emit(Event::MediaThumbnail {
                    source: (*source).to_owned(),
                    path: thumb,
                });
            }
        }
        if let Some((thumb, _)) = self.files.image(1) {
            self.emit(Event::MediaThumbnail {
                source: VIDEO_SOURCE.to_owned(),
                path: thumb,
            });
        }
    }

    /// Applies `change` to message `item_id` of the open room and emits the update.
    pub(super) fn modify(
        &mut self,
        room_id: &str,
        item_id: &str,
        change: impl FnOnce(&mut MessageItem),
    ) {
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            return;
        };
        let Some(pos) = open.items.iter().position(|i| i.id == item_id) else {
            return;
        };
        if let TimelineItemKind::Message(m) = &mut open.items[pos].kind {
            change(m);
        }
        if pos >= open.loaded_from {
            let value = open.items[pos].clone();
            let index = pos - open.loaded_from;
            self.emit(Event::Timeline {
                room_id: room_id.to_owned(),
                diffs: vec![ListDiff::Set { index, value }],
            });
        }
    }

    fn find_message(&self, room_id: &str, item_id: &str) -> Option<MessageItem> {
        let open = self.open.as_ref().filter(|o| o.room_id == room_id)?;
        open.items
            .iter()
            .find(|i| i.id == item_id)
            .and_then(|i| match &i.kind {
                TimelineItemKind::Message(m) => Some(m.clone()),
                _ => None,
            })
    }

    /// Appends an own message as a local echo that turns sent shortly after.
    pub(super) fn push_own(
        &mut self,
        room_id: &str,
        content: MessageContent,
        reply_to: Option<ReplyPreview>,
    ) {
        let ts = now_ms();
        let editable = matches!(content, MessageContent::Text { .. });
        let Some(open) = self.open.as_mut().filter(|o| o.room_id == room_id) else {
            self.emit(Event::Error(crate::UserError::RoomNotOpen));
            return;
        };
        open.next_txn += 1;
        let txn = format!("txn{}", open.next_txn);
        let mut diffs = Vec::new();
        let last_day = open.items.iter().rev().find_map(|i| match &i.kind {
            TimelineItemKind::Message(m) => Some(m.timestamp_ms / DAY_MS),
            _ => None,
        });
        if last_day != Some(ts / DAY_MS) {
            let divider = TimelineItem {
                id: format!("day-{txn}"),
                kind: TimelineItemKind::DateDivider { timestamp_ms: ts },
            };
            open.items.push(divider.clone());
            diffs.push(ListDiff::PushBack(divider));
        }
        let item = TimelineItem {
            id: format!("local-{txn}"),
            kind: TimelineItemKind::Message(MessageItem {
                mentions_me: false,
                event_id: None,
                transaction_id: Some(txn.clone()),
                sender: me(),
                is_own: true,
                timestamp_ms: ts,
                content,
                edited: false,
                send_state: SendState::Sending,
                read_by: Vec::new(),
                reactions: Vec::new(),
                reply_to,
                editable,
                thread_replies: 0,
            }),
        };
        open.items.push(item.clone());
        diffs.push(ListDiff::PushBack(item));
        self.emit(Event::Timeline {
            room_id: room_id.to_owned(),
            diffs,
        });
        self.after(
            600,
            super::Later::SendDone {
                room_id: room_id.to_owned(),
                txn,
                fail: false,
            },
        );
    }

    pub(super) fn handle_media(&mut self, command: Command) {
        match command {
            Command::SendMedia {
                room_id,
                path,
                caption,
                reply_to,
            } => self.send_media(&room_id, &path, caption, reply_to.as_deref()),
            Command::ToggleReaction {
                room_id,
                item_id,
                key,
            } => self.modify(&room_id, &item_id, |m| {
                if let Some(pos) = m.reactions.iter().position(|r| r.key == key) {
                    let reaction = &mut m.reactions[pos];
                    if reaction.own {
                        reaction.own = false;
                        reaction.count -= 1;
                    } else {
                        reaction.own = true;
                        reaction.count += 1;
                    }
                    if reaction.count == 0 {
                        m.reactions.remove(pos);
                    }
                } else {
                    m.reactions.push(Reaction {
                        key,
                        count: 1,
                        own: true,
                    });
                }
            }),
            Command::SendReply {
                room_id,
                item_id,
                body,
            } => {
                let quoted = self.find_message(&room_id, &item_id);
                let preview = quoted.map(|m| ReplyPreview {
                    event_id: m.event_id.clone().unwrap_or_default(),
                    sender: Some(m.sender.clone()),
                    body: Text::new(quote_text(&m.content)),
                    media: match &m.content {
                        MessageContent::Media { info, .. } => Some(info.kind),
                        _ => None,
                    },
                });
                self.push_own(&room_id, MessageContent::Text { body, html: None }, preview);
            }
            Command::EditMessage {
                room_id,
                item_id,
                body,
            } => self.modify(&room_id, &item_id, |m| {
                match &mut m.content {
                    MessageContent::Media { body: old, info } => {
                        *old = body.clone();
                        info.caption = Some(body);
                    }
                    other => {
                        *other = MessageContent::Text { body, html: None };
                    }
                }
                m.edited = true;
            }),
            Command::Redact { room_id, item_id } => self.modify(&room_id, &item_id, |m| {
                m.content = MessageContent::Redacted;
                m.reactions.clear();
                m.reply_to = None;
                m.editable = false;
            }),
            Command::Forward {
                item_id,
                target_room_id,
                room_id,
            } => {
                if let Some(m) = self.find_message(&room_id, &item_id) {
                    self.bump_room(&target_room_id, me(), true, &m.content, SendState::Sent);
                }
            }
            Command::FetchMedia {
                room_id,
                item_id,
                purpose,
            } => self.fetch(&room_id, &item_id, purpose),
            Command::StartVoiceRecording => {
                self.voice.recording = Some(Instant::now());
            }
            Command::StopVoiceRecording {
                send,
                room_id,
                reply_to,
            } => {
                let Some(started) = self.voice.recording.take() else {
                    return;
                };
                if send {
                    let ms = u64::try_from(started.elapsed().as_millis())
                        .unwrap_or(0)
                        .max(1000);
                    let mut info =
                        media_info(MediaKind::Voice, "Voice message.ogg", "mxc://mock/voice0");
                    info.duration_ms = Some(ms);
                    info.waveform = fake_waveform(3);
                    let preview = reply_to
                        .and_then(|id| self.find_message(&room_id, &id))
                        .map(|m| ReplyPreview {
                            event_id: m.event_id.clone().unwrap_or_default(),
                            sender: Some(m.sender.clone()),
                            body: Text::new(quote_text(&m.content)),
                            media: None,
                        });
                    self.push_own(
                        &room_id,
                        MessageContent::Media {
                            body: Text::new("Voice message.ogg"),
                            info,
                        },
                        preview,
                    );
                }
            }
            Command::PlayVoice {
                room_id,
                item_id,
                speed,
            } => {
                let duration = self
                    .find_message(&room_id, &item_id)
                    .and_then(|m| match m.content {
                        MessageContent::Media { info, .. } => info.duration_ms,
                        _ => None,
                    })
                    .unwrap_or(5_000);
                let resume = self
                    .voice
                    .playing
                    .as_ref()
                    .filter(|p| p.item_id == item_id && p.paused)
                    .map(|p| p.paused_at);
                self.voice.playing = Some(Playing {
                    item_id,
                    started: Instant::now(),
                    from_ms: resume.unwrap_or(0),
                    speed: speed.factor(),
                    duration_ms: duration,
                    paused: false,
                    paused_at: 0,
                });
            }
            Command::PauseVoice => {
                if let Some(p) = self.voice.playing.as_mut() {
                    p.paused_at = p.position();
                    p.paused = true;
                    let event = Event::VoicePlayback {
                        item_id: p.item_id.clone(),
                        state: VoiceState::Paused,
                        position_ms: p.paused_at,
                    };
                    self.emit(event);
                }
            }
            Command::SetVoiceSpeed { speed } => {
                if let Some(p) = self.voice.playing.as_mut() {
                    p.from_ms = p.position();
                    p.started = Instant::now();
                    p.speed = speed.factor();
                }
            }
            _ => {}
        }
    }

    fn send_media(
        &mut self,
        room_id: &str,
        path: &Path,
        caption: Option<Text>,
        reply_to: Option<&str>,
    ) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let kind = match extension.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" => MediaKind::Image,
            "mp4" | "webm" | "mkv" | "mov" => MediaKind::Video,
            "mp3" | "ogg" | "wav" | "flac" => MediaKind::Audio,
            _ => MediaKind::File,
        };
        let source = format!("mxc://mock/sent{}", now_ms());
        let mut info = media_info(kind, &name, &source);
        info.size = std::fs::metadata(path).ok().map(|m| m.len());
        info.caption = caption.filter(|c| !c.as_str().trim().is_empty());
        info.upload_progress = Some(35);
        if kind == MediaKind::Image
            && let Ok(bytes) = std::fs::read(path)
            && let Ok(shrunk) = crate::media::shrink_image(&bytes, crate::media::THUMBNAIL_SIZE)
        {
            info.width = Some(shrunk.original.0);
            info.height = Some(shrunk.original.1);
            let thumb = self.files.dir().join(format!("sent.{}", shrunk.extension));
            if std::fs::write(&thumb, &shrunk.data).is_ok() {
                self.emit(Event::MediaThumbnail {
                    source: source.clone(),
                    path: thumb,
                });
            }
        }
        let preview = reply_to
            .and_then(|id| self.find_message(room_id, id))
            .map(|m| ReplyPreview {
                event_id: m.event_id.clone().unwrap_or_default(),
                sender: Some(m.sender.clone()),
                body: Text::new(quote_text(&m.content)),
                media: None,
            });
        let body = info
            .caption
            .clone()
            .unwrap_or_else(|| Text::new(name.clone()));
        self.push_own(room_id, MessageContent::Media { body, info }, preview);
    }

    fn fetch(&mut self, room_id: &str, item_id: &str, purpose: MediaPurpose) {
        let found = self
            .find_message(room_id, item_id)
            .and_then(|m| match m.content {
                MessageContent::Media { info, .. } => Some(info),
                _ => None,
            });
        let path = found.and_then(|info| {
            let source = info.source.as_str();
            if source == VIDEO_SOURCE {
                return self.files.clip();
            }
            match IMAGES.iter().position(|(s, _, _)| *s == source) {
                Some(n) => self.files.image(n).map(|(_, full)| full),
                None => self.files.file(&info.file_name, "Ferrolattice mock file\n"),
            }
        });
        let path = match (&purpose, path) {
            (MediaPurpose::SaveTo(destination), Some(path)) => std::fs::copy(path, destination)
                .ok()
                .map(|_| destination.clone()),
            (_, path) => path,
        };
        if path.is_none() {
            self.emit(Event::Error(crate::UserError::MediaFailed));
        }
        self.emit(Event::MediaFetched {
            item_id: item_id.to_owned(),
            purpose,
            path,
        });
    }

    /// Progress of the simulated recording and playback; called every loop.
    pub(super) fn tick_voice(&mut self) {
        let now = Instant::now();
        if self
            .voice
            .last_tick
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(100))
        {
            return;
        }
        self.voice.last_tick = Some(now);
        if let Some(started) = self.voice.recording {
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            #[allow(clippy::cast_possible_truncation)]
            let level = ((elapsed as f32 / 140.0).sin().abs() * 70.0) as u8 + 10;
            self.emit(Event::VoiceRecording {
                elapsed_ms: elapsed,
                level,
            });
        }
        let Some(p) = self.voice.playing.as_ref().filter(|p| !p.paused) else {
            return;
        };
        let position = p.position();
        let finished = position >= p.duration_ms;
        let event = Event::VoicePlayback {
            item_id: p.item_id.clone(),
            state: if finished {
                VoiceState::Finished
            } else {
                VoiceState::Playing
            },
            position_ms: position.min(p.duration_ms),
        };
        if finished {
            self.voice.playing = None;
        }
        self.emit(event);
    }
}

/// Short plain text of a message for quoting.
fn quote_text(content: &MessageContent) -> String {
    match content {
        MessageContent::Text { body, .. }
        | MessageContent::Emote { body }
        | MessageContent::Notice { body } => body.as_str().chars().take(120).collect(),
        MessageContent::Media { info, .. } => info.file_name.clone(),
        _ => String::new(),
    }
}

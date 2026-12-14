//! User actions and backend events around media, reactions, replies, edits,
//! voice messages and the emoji picker (child module of `state`, so it can
//! reach the UI state).

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    time::Duration,
};

use ferrolattice_core::{Command, MediaPurpose, Text, UserError, VoiceSpeed, VoiceState};
use slint::{ComponentHandle as _, Model as _, SharedString};

use super::{Ui, with};
use crate::{AppState, TimelineRow, emoji, format, platform};

/// What the composer is doing besides sending a new message.
#[derive(Default)]
pub enum Compose {
    #[default]
    New,
    /// Replying to the message with this item ID.
    Reply(String),
    /// Editing the message with this item ID.
    Edit(String),
}

#[derive(Default)]
pub struct MediaState {
    compose: Compose,
    /// Files waiting for the send dialog, and the one it currently shows.
    pending: VecDeque<PathBuf>,
    sending: Option<PathBuf>,
    viewer_item: Option<String>,
    forward_item: Option<String>,
    /// Item IDs of messages whose file was saved: where.
    saved: HashMap<String, PathBuf>,
    voice_speed: VoiceSpeedIndex,
    #[cfg(not(target_os = "android"))]
    clipboard: Option<arboard::Clipboard>,
    #[cfg(any(test, not(target_os = "android")))]
    clipboard_temp: Option<tempfile::TempDir>,
    highlight_timer: slint::Timer,
    jump_timer: slint::Timer,
    pending_jump: Option<(String, u8)>,
    /// Message a reaction picked from the full picker goes to.
    picker_item: Option<String>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct VoiceSpeedIndex(i32);

impl VoiceSpeedIndex {
    fn speed(self) -> VoiceSpeed {
        match self.0 {
            1 => VoiceSpeed::Fast,
            2 => VoiceSpeed::Faster,
            _ => VoiceSpeed::Normal,
        }
    }
}

/// Connects the callbacks of `AppState`.
pub fn install(app: &AppState<'_>) {
    app.on_react(|index, key| {
        with(|ui| ui.react(index, &key));
    });
    app.on_emoji_picked(|emoji| {
        with(|ui| ui.emoji_picked(&emoji));
    });
    app.on_reply_to(|index| {
        with(|ui| ui.start_reply(index));
    });
    app.on_edit_message(|index| {
        with(|ui| ui.start_edit(index));
    });
    app.on_delete_message(|index| {
        with(|ui| ui.delete(index));
    });
    #[cfg(not(target_os = "android"))]
    app.on_copy_message(|index| {
        with(|ui| ui.copy(index));
    });
    app.on_forward_message(|index| {
        with(|ui| ui.open_forward(index));
    });
    app.on_forward_query(|query| {
        with(|ui| ui.fill_forward(&query));
    });
    app.on_forward_to(|room_id| {
        with(|ui| ui.forward_to(&room_id));
    });
    app.on_media_clicked(|index| {
        with(|ui| ui.media_clicked(index));
    });
    #[cfg(not(target_os = "android"))]
    app.on_save_media(|index| {
        with(|ui| ui.save_media(index));
    });
    #[cfg(not(target_os = "android"))]
    app.on_show_in_folder(|index| {
        with(|ui| ui.show_in_folder(index));
    });
    app.on_voice_toggle(|index| {
        with(|ui| ui.voice_toggle(index));
    });
    app.on_voice_speed_clicked(|| {
        with(Ui::voice_speed_clicked);
    });
    app.on_jump_to(|event_id| {
        with(|ui| ui.jump_to(&event_id));
    });
    #[cfg(not(target_os = "android"))]
    app.on_attach(|| {
        with(|ui| {
            if let Some(room_id) = ui.open_room.clone() {
                pick_in_background(
                    move |ui, files| {
                        if ui.open_room.as_ref() == Some(&room_id) {
                            ui.queue_files(files);
                        }
                    },
                    platform::pick_files,
                );
            }
        });
    });
    #[cfg(not(target_os = "android"))]
    app.on_paste(|| with(Ui::paste).unwrap_or(false));
    app.on_send_confirm(|caption| {
        with(|ui| ui.send_confirm(&caption));
    });
    app.on_send_cancel(|| {
        with(Ui::send_cancel);
    });
    app.on_start_recording(|| {
        with(Ui::start_recording);
    });
    app.on_stop_recording(|send| {
        with(|ui| ui.stop_recording(send));
    });
    app.on_cancel_compose(|| {
        with(Ui::cancel_compose);
    });
    app.on_viewer_close(|| {
        with(Ui::close_viewer);
    });
    #[cfg(not(target_os = "android"))]
    app.on_save_viewer(|| {
        with(Ui::save_viewer);
    });
    app.on_emoji_query(|query, category| {
        with(|ui| ui.emoji_query(&query, usize::try_from(category).unwrap_or(0)));
    });
    app.on_open_picker(|mode, index| {
        with(|ui| ui.open_picker(mode, index));
    });
}

/// Lets the window take dropped files (X11 and Windows; winit does not
/// report drops on Wayland).
#[cfg(not(target_os = "android"))]
pub fn install_drop(window: &crate::MainWindow) {
    use slint::winit_030::{EventResult, WinitWindowAccessor as _, winit::event::WindowEvent};
    window.window().on_winit_window_event(|_, event| {
        if let WindowEvent::DroppedFile(path) = event {
            let path = path.clone();
            with(|ui| ui.queue_files(vec![path]));
        }
        EventResult::Propagate
    });
}

/// Runs `pick` (a blocking dialog) on a helper thread and hands the result to
/// the UI thread.
#[cfg(not(target_os = "android"))]
pub(super) fn pick_in_background<T: Send + 'static>(
    done: impl FnOnce(&mut Ui, T) + Send + 'static,
    pick: impl FnOnce() -> T + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name("ferrolattice-dialog".to_owned())
        .spawn(move || {
            let result = pick();
            let _ = slint::invoke_from_event_loop(move || {
                with(|ui| done(ui, result));
            });
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not open a dialog");
    }
}

impl Ui {
    fn row(&self, index: i32) -> Option<TimelineRow> {
        self.timeline.model.row_data(usize::try_from(index).ok()?)
    }

    fn update_row(&self, id: &str, change: impl FnOnce(&mut TimelineRow)) {
        if let Some(index) = self.timeline.model.iter().position(|r| r.id == id)
            && let Some(mut row) = self.timeline.model.row_data(index)
        {
            change(&mut row);
            self.timeline.model.set_row_data(index, row);
        }
    }

    // ---- reactions, replies, edits ----

    fn react(&mut self, index: i32, key: &str) {
        if let (Some(row), Some(room_id)) = (self.row(index), self.open_room.clone()) {
            self.mark_reaction_pop(&row.id, key);
            self.send(Command::ToggleReaction {
                room_id,
                item_id: row.id.to_string(),
                key: key.to_owned(),
            });
        }
    }

    /// Lets the chip of this reaction pop once it shows as the user's own.
    fn mark_reaction_pop(&self, item_id: &str, key: &str) {
        self.app(|a| {
            a.set_reaction_pop_id(item_id.into());
            a.set_reaction_pop_key(key.into());
        });
    }

    fn start_reply(&mut self, index: i32) {
        let Some(row) = self.row(index) else { return };
        let name = if row.outgoing {
            None
        } else {
            Some(row.sender.to_string())
        };
        let text = if row.media_kind != 0 && row.text.is_empty() {
            row.file_name.to_string()
        } else {
            row.text.replace('\n', " ")
        };
        self.media.compose = Compose::Reply(row.id.to_string());
        self.app(|a| {
            a.set_compose_mode(1);
            // An empty name stands for "You" (translated in the UI).
            a.set_compose_name(name.unwrap_or_default().into());
            a.set_compose_text(text.chars().take(120).collect::<String>().into());
            a.set_focus_token(a.get_focus_token().wrapping_add(1));
        });
    }

    fn start_edit(&mut self, index: i32) {
        let Some(row) = self.row(index) else { return };
        if !row.can_edit {
            return;
        }
        self.reset_composer_extras();
        self.media.compose = Compose::Edit(row.id.to_string());
        self.app(|a| {
            a.set_compose_mode(2);
            a.set_compose_text(row.text.clone());
            a.set_composer_prefill(row.text.clone());
            a.set_composer_prefill_token(a.get_composer_prefill_token().wrapping_add(1));
        });
    }

    pub(super) fn cancel_compose(&mut self) {
        let was_edit = matches!(self.media.compose, Compose::Edit(_));
        self.media.compose = Compose::New;
        self.app(|a| a.set_compose_mode(0));
        if was_edit {
            self.close_mentions();
            self.draft_restore();
        }
    }

    /// Sends the composer text as a message, reply or edit.
    pub(super) fn send_composed(&mut self, room_id: String, text: &str) {
        let body = Text::new(text);
        let command = match std::mem::take(&mut self.media.compose) {
            Compose::New => Command::SendText { room_id, body },
            Compose::Reply(item_id) => Command::SendReply {
                room_id,
                item_id,
                body,
            },
            Compose::Edit(item_id) => Command::EditMessage {
                room_id,
                item_id,
                body,
            },
        };
        self.app(|a| a.set_compose_mode(0));
        self.send(command);
    }

    fn reply_target(&self) -> Option<String> {
        match &self.media.compose {
            Compose::Reply(id) => Some(id.clone()),
            _ => None,
        }
    }

    fn delete(&mut self, index: i32) {
        if let (Some(row), Some(room_id)) = (self.row(index), self.open_room.clone()) {
            self.send(Command::Redact {
                room_id,
                item_id: row.id.to_string(),
            });
        }
    }

    #[cfg(not(target_os = "android"))]
    fn copy(&mut self, index: i32) {
        let Some(row) = self.row(index) else { return };
        let text = row.text.to_string();
        if text.is_empty() {
            return;
        }
        // The clipboard object must stay alive so other programs can still
        // read the text on X11 and Wayland.
        if self.media.clipboard.is_none() {
            self.media.clipboard = arboard::Clipboard::new().ok();
        }
        if let Some(clipboard) = self.media.clipboard.as_mut()
            && let Err(error) = clipboard.set_text(text)
        {
            tracing::warn!(%error, "could not copy to the clipboard");
        }
    }

    pub(super) fn jump_to(&mut self, event_id: &str) {
        self.cancel_jump();
        if !event_id.is_empty() {
            // One click must never start an unbounded history download.
            self.find_quote(event_id, 10);
        }
    }

    pub(super) fn find_quote(&mut self, event_id: &str, pages_left: u8) {
        let Some(index) = self
            .timeline
            .model
            .iter()
            .position(|r| r.event_id == event_id)
        else {
            use ferrolattice_core::PaginationState;
            let remaining = match self.pagination {
                PaginationState::Loading => pages_left,
                PaginationState::Idle if pages_left > 0 => {
                    self.load_older();
                    pages_left - 1
                }
                _ => {
                    self.on_error(43);
                    return;
                }
            };
            self.media.pending_jump = Some((event_id.to_owned(), remaining));
            return;
        };
        let id = self.timeline.model.row_data(index).map(|r| r.id);
        self.app(|a| {
            a.set_jump_row(i32::try_from(index).unwrap_or(0));
            a.set_jump_token(a.get_jump_token().wrapping_add(1));
            a.set_highlight_id(id.clone().unwrap_or_default());
        });
        let weak = self.window.clone();
        self.media.highlight_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(1600),
            move || {
                if let Some(w) = weak.upgrade() {
                    w.global::<AppState>().set_highlight_id(SharedString::new());
                }
            },
        );
    }

    // ---- forwarding ----

    fn open_forward(&mut self, index: i32) {
        let Some(row) = self.row(index) else { return };
        self.media.forward_item = Some(row.id.to_string());
        self.fill_forward("");
        self.app(|a| a.set_forward_open(true));
    }

    fn fill_forward(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        let rooms: Vec<_> = self
            .rooms
            .model
            .iter()
            .filter(|r| !r.invite && (query.is_empty() || r.name.to_lowercase().contains(&query)))
            .collect();
        self.app(|a| a.set_forward_rooms(slint::ModelRc::new(slint::VecModel::from(rooms))));
    }

    fn forward_to(&mut self, target: &str) {
        if let (Some(item_id), Some(room_id)) =
            (self.media.forward_item.take(), self.open_room.clone())
        {
            self.send(Command::Forward {
                room_id,
                item_id,
                target_room_id: target.to_owned(),
            });
        }
        self.app(|a| {
            a.set_forward_open(false);
            a.set_forward_rooms(slint::ModelRc::default());
        });
    }

    // ---- opening, viewing, saving ----

    fn media_clicked(&mut self, index: i32) {
        let Some(row) = self.row(index) else { return };
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        match row.media_kind {
            1 | 6 => {
                self.media.viewer_item = Some(row.id.to_string());
                self.app(|a| {
                    a.set_viewer_title(row.file_name.clone());
                    a.set_viewer_image(slint::Image::default());
                    a.set_viewer_loading(true);
                    a.set_viewer_open(true);
                });
                self.send(Command::FetchMedia {
                    room_id,
                    item_id: row.id.to_string(),
                    purpose: MediaPurpose::View,
                });
            }
            #[cfg(target_os = "android")]
            _ => self.on_error(crate::errors::code(UserError::MediaFailed)),
            #[cfg(not(target_os = "android"))]
            _ => {
                self.update_row(&row.id, |r| r.file_state = 1);
                self.send(Command::FetchMedia {
                    room_id,
                    item_id: row.id.to_string(),
                    purpose: MediaPurpose::Open,
                });
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn save_media(&mut self, index: i32) {
        let Some(row) = self.row(index) else { return };
        self.save_item(row.id.to_string(), row.file_name.to_string());
    }

    #[cfg(not(target_os = "android"))]
    pub(super) fn save_item(&self, item_id: String, name: String) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        pick_in_background(
            move |ui, path: Option<PathBuf>| {
                let Some(path) = path.filter(|_| ui.open_room.as_ref() == Some(&room_id)) else {
                    return;
                };
                ui.update_row(&item_id, |r| r.file_state = 1);
                ui.send(Command::FetchMedia {
                    room_id,
                    item_id,
                    purpose: MediaPurpose::SaveTo(path),
                });
            },
            move || platform::pick_save_path(&name),
        );
    }

    #[cfg(not(target_os = "android"))]
    fn show_in_folder(&mut self, index: i32) {
        let Some(row) = self.row(index) else { return };
        if let Some(path) = self.media.saved.get(row.id.as_str()) {
            platform::show_in_folder(path);
        } else if let Some(room_id) = self.open_room.clone() {
            self.send(Command::FetchMedia {
                room_id,
                item_id: row.id.to_string(),
                purpose: MediaPurpose::ShowInFolder,
            });
        }
    }

    pub(super) fn close_viewer(&mut self) {
        self.media.viewer_item = None;
        self.app(|a| {
            a.set_viewer_open(false);
            a.set_viewer_loading(false);
            a.set_viewer_image(slint::Image::default());
        });
    }

    #[cfg(not(target_os = "android"))]
    fn save_viewer(&mut self) {
        if let Some(item_id) = self.media.viewer_item.clone() {
            let name = self
                .window
                .upgrade()
                .map(|w| w.global::<AppState>().get_viewer_title().to_string())
                .unwrap_or_default();
            self.save_item(item_id, name);
        }
    }

    /// A requested file arrived (or failed).
    pub(super) fn on_media_fetched(
        &mut self,
        item_id: &str,
        purpose: &MediaPurpose,
        path: Option<PathBuf>,
    ) {
        let source = self
            .timeline
            .model
            .iter()
            .zip(&self.timeline.meta)
            .find(|(row, _)| row.id == item_id)
            .and_then(|(_, meta)| meta.media_source.clone());
        match (purpose, path) {
            (MediaPurpose::View, path) => {
                if self.media.viewer_item.as_deref() != Some(item_id) {
                    return;
                }
                let image = path.and_then(|p| slint::Image::load_from_path(&p).ok());
                self.app(|a| {
                    a.set_viewer_loading(false);
                    match image {
                        Some(image) => a.set_viewer_image(image),
                        None => a.set_viewer_open(false),
                    }
                });
            }
            (purpose, path) => {
                let ok = path.is_some();
                if ok && let Some(source) = source {
                    self.avatars.downloaded.insert(source);
                }
                self.update_row(item_id, |r| r.file_state = if ok { 2 } else { 0 });
                if let Some(path) = path {
                    match purpose {
                        #[cfg(not(target_os = "android"))]
                        MediaPurpose::Open => platform::open_path(&path),
                        #[cfg(not(target_os = "android"))]
                        MediaPurpose::ShowInFolder => platform::show_in_folder(&path),
                        MediaPurpose::SaveTo(_) => {
                            self.media.saved.insert(item_id.to_owned(), path);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// A thumbnail was written: show it in every row that waits for it.
    pub(super) fn on_media_thumbnail(&mut self, source: &str, path: &std::path::Path) {
        let Some(image) = self.avatars.insert_thumb(source, path) else {
            return;
        };
        for (i, meta) in self.timeline.meta.iter().enumerate() {
            if meta.media_source.as_deref() != Some(source) {
                continue;
            }
            if let Some(mut row) = self.timeline.model.row_data(i) {
                row.thumb = image.clone();
                row.has_thumb = true;
                self.timeline.model.set_row_data(i, row);
            }
        }
    }

    // ---- sending files ----

    /// Adds files to the send dialog (attach button, drop, paste).
    #[cfg(not(target_os = "android"))]
    pub(super) fn queue_files(&mut self, files: Vec<PathBuf>) {
        if self.open_room.is_none() {
            return;
        }
        self.media
            .pending
            .extend(files.into_iter().filter(|f| f.is_file()));
        if self.media.sending.is_none() {
            self.show_next_file();
        } else {
            self.app(|a| {
                a.set_send_more(i32::try_from(self.media.pending.len()).unwrap_or(0));
            });
        }
    }

    fn show_next_file(&mut self) {
        let Some(path) = self.media.pending.pop_front() else {
            self.media.sending = None;
            self.app(|a| a.set_send_open(false));
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let size = std::fs::metadata(&path)
            .map(|m| format::size(m.len()))
            .unwrap_or_default();
        let more = i32::try_from(self.media.pending.len()).unwrap_or(0);
        self.media.sending = Some(path.clone());
        self.app(|a| {
            a.set_send_name(name.into());
            a.set_send_size(size.into());
            a.set_send_more(more);
            a.set_send_has_preview(false);
            a.set_send_preview(slint::Image::default());
            a.set_send_open(true);
        });
        // Decode a small preview off the UI thread.
        let _ = std::thread::Builder::new()
            .name("ferrolattice-preview".to_owned())
            .spawn(move || {
                let Some(buffer) = platform::preview(&path, 480) else {
                    return;
                };
                let _ = slint::invoke_from_event_loop(move || {
                    with(|ui| {
                        if ui.media.sending.as_ref() == Some(&path) {
                            ui.app(|a| {
                                a.set_send_preview(slint::Image::from_rgba8(buffer));
                                a.set_send_has_preview(true);
                            });
                        }
                    });
                });
            });
    }

    fn send_confirm(&mut self, caption: &str) {
        let (Some(path), Some(room_id)) = (self.media.sending.take(), self.open_room.clone())
        else {
            return;
        };
        let caption = Some(caption.trim())
            .filter(|c| !c.is_empty())
            .map(Text::new);
        let reply_to = self.reply_target();
        // A reply applies to the first file only.
        if reply_to.is_some() {
            self.media.compose = Compose::New;
            self.app(|a| a.set_compose_mode(0));
        }
        self.send(Command::SendMedia {
            room_id,
            path,
            caption,
            reply_to,
        });
        self.app(|a| a.set_scroll_token(a.get_scroll_token().wrapping_add(1)));
        self.show_next_file();
    }

    fn send_cancel(&mut self) {
        self.media.sending = None;
        self.media.pending.clear();
        self.app(|a| a.set_send_open(false));
    }

    /// Ctrl+V: takes a picture or files from the clipboard. `false` leaves
    /// the paste to the text field.
    #[cfg(not(target_os = "android"))]
    fn paste(&mut self) -> bool {
        if self.open_room.is_none() {
            return false;
        }
        if self.media.clipboard.is_none() {
            self.media.clipboard = arboard::Clipboard::new().ok();
        }
        let files = self.media.clipboard.as_mut().and_then(|clipboard| {
            platform::clipboard_files(clipboard, &mut self.media.clipboard_temp)
        });
        match files {
            Some(files) => {
                self.queue_files(files);
                true
            }
            None => false,
        }
    }

    // ---- voice ----

    fn start_recording(&mut self) {
        if self.open_room.is_none() {
            return;
        }
        self.send(Command::StartVoiceRecording);
        self.app(|a| {
            a.set_recording_ms(0);
            a.set_recording_level(0);
            a.set_recording(true);
        });
    }

    fn stop_recording(&mut self, send: bool) {
        let Some(room_id) = self.open_room.clone() else {
            return;
        };
        let reply_to = if send { self.reply_target() } else { None };
        if reply_to.is_some() {
            self.media.compose = Compose::New;
            self.app(|a| a.set_compose_mode(0));
        }
        self.send(Command::StopVoiceRecording {
            send,
            room_id,
            reply_to,
        });
        self.app(|a| {
            a.set_recording(false);
            if send {
                a.set_scroll_token(a.get_scroll_token().wrapping_add(1));
            }
        });
    }

    /// The backend stopped or failed recording.
    pub(super) fn recording_failed(&self) {
        self.app(|a| a.set_recording(false));
    }

    pub(super) fn on_voice_recording(&self, elapsed_ms: u64, level: u8) {
        self.app(|a| {
            a.set_recording_ms(i32::try_from(elapsed_ms).unwrap_or(i32::MAX));
            a.set_recording_level(i32::from(level));
        });
    }

    fn voice_toggle(&mut self, index: i32) {
        let (Some(row), Some(room_id)) = (self.row(index), self.open_room.clone()) else {
            return;
        };
        let (current, state) = self
            .window
            .upgrade()
            .map(|w| {
                let a = w.global::<AppState>();
                (a.get_voice_item_id(), a.get_voice_state())
            })
            .unwrap_or_default();
        if current == row.id && state == 1 {
            self.send(Command::PauseVoice);
        } else {
            self.send(Command::PlayVoice {
                room_id,
                item_id: row.id.to_string(),
                speed: self.media.voice_speed.speed(),
            });
            // Shows the pause button at once; the backend confirms.
            self.app(|a| {
                if a.get_voice_item_id() != row.id {
                    a.set_voice_position_ms(0);
                }
                a.set_voice_item_id(row.id.clone());
                a.set_voice_state(1);
            });
        }
    }

    fn voice_speed_clicked(&mut self) {
        let next = (self.media.voice_speed.0 + 1) % 3;
        self.media.voice_speed = VoiceSpeedIndex(next);
        self.app(|a| a.set_voice_speed_index(next));
        self.send(Command::SetVoiceSpeed {
            speed: self.media.voice_speed.speed(),
        });
    }

    pub(super) fn on_voice_playback(&self, item_id: &str, state: VoiceState, position_ms: u64) {
        self.app(|a| {
            a.set_voice_item_id(item_id.into());
            a.set_voice_position_ms(i32::try_from(position_ms).unwrap_or(i32::MAX));
            a.set_voice_state(match state {
                VoiceState::Playing => 1,
                VoiceState::Paused => 2,
                _ => 0,
            });
        });
    }

    // ---- emoji picker ----

    fn open_picker(&mut self, mode: i32, index: i32) {
        self.media.picker_item = if mode == 1 {
            self.row(index).map(|r| r.id.to_string())
        } else {
            None
        };
        self.emoji_query("", 0);
        self.app(|a| {
            a.set_picker_mode(mode);
            a.set_picker_index(index);
            a.set_picker_open(true);
        });
    }

    fn emoji_query(&mut self, query: &str, category: usize) {
        let category = category.min(emoji::CATEGORIES - 1);
        let rows = emoji::rows(&emoji::find(query, category));
        self.app(|a| {
            a.set_picker_category(i32::try_from(category).unwrap_or(0));
            a.set_emoji_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
        });
    }

    fn emoji_picked(&mut self, emoji: &str) {
        let mode = self
            .window
            .upgrade()
            .map_or(0, |w| w.global::<AppState>().get_picker_mode());
        if mode == 1 {
            if let (Some(item_id), Some(room_id)) =
                (self.media.picker_item.take(), self.open_room.clone())
            {
                self.mark_reaction_pop(&item_id, emoji);
                self.send(Command::ToggleReaction {
                    room_id,
                    item_id,
                    key: emoji.to_owned(),
                });
            }
            self.app(|a| a.set_picker_open(false));
        } else {
            // The picker stays open so several emojis can be added.
            self.app(|a| {
                a.set_composer_insert(emoji.into());
                a.set_composer_insert_token(a.get_composer_insert_token().wrapping_add(1));
            });
        }
    }

    /// Forgets everything that belongs to the open chat.
    pub(super) fn resume_jump(&mut self) {
        let Some((target, remaining)) = self.media.pending_jump.take() else {
            return;
        };
        // Give the timeline diffs from this page a chance to reach the UI.
        self.media.jump_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(100),
            move || {
                with(|ui| ui.find_quote(&target, remaining));
            },
        );
    }

    pub(super) fn cancel_jump(&mut self) {
        self.media.pending_jump = None;
        self.media.jump_timer.stop();
    }

    pub(super) fn reset_media(&mut self) {
        self.cancel_jump();
        self.media.compose = Compose::New;
        self.media.pending.clear();
        self.media.sending = None;
        self.media.viewer_item = None;
        self.media.forward_item = None;
        self.media.picker_item = None;
        self.app(|a| {
            a.set_compose_mode(0);
            a.set_compose_name(SharedString::new());
            a.set_compose_text(SharedString::new());
            a.set_composer_prefill(SharedString::new());
            a.set_composer_insert(SharedString::new());
            a.set_viewer_image(slint::Image::default());
            a.set_viewer_title(SharedString::new());
            a.set_send_preview(slint::Image::default());
            a.set_send_name(SharedString::new());
            a.set_send_size(SharedString::new());
            a.set_forward_rooms(slint::ModelRc::default());
            a.set_highlight_id(SharedString::new());
            a.set_voice_item_id(SharedString::new());
            a.set_voice_state(0);
            a.set_send_open(false);
            a.set_viewer_open(false);
            a.set_forward_open(false);
            a.set_picker_open(false);
            a.set_menu_open(false);
            a.set_recording(false);
        });
    }
}

/// Texts the UI cannot know: error codes that end a recording.
pub fn ends_recording(error: UserError) -> bool {
    matches!(error, UserError::MicrophoneUnavailable)
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc, time::Duration};

    use ferrolattice_core::{BackendConfig, Event, PaginationState, SessionState};
    use slint::{
        ComponentHandle as _,
        platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow},
    };

    use crate::{AppState, MainWindow, TimelineRow, state};

    struct Headless(Rc<Cell<Duration>>);

    impl Platform for Headless {
        fn duration_since_start(&self) -> Duration {
            self.0.get()
        }

        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(
                slint::platform::software_renderer::RepaintBufferType::NewBuffer,
            ))
        }
    }

    #[test]
    fn jump_after_pagination_and_clear_private_media_on_logout() -> anyhow::Result<()> {
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless(clock.clone())))?;
        let window = MainWindow::new()?;
        let dir = tempfile::tempdir()?;
        let (backend, _events) = ferrolattice_core::spawn_with(BackendConfig::in_dir(dir.path()))?;
        state::install(&window, backend);
        let app = window.global::<AppState>();
        state::with(|ui| {
            ui.open_room = Some("test".into());
            ui.pagination = PaginationState::Loading;
        });
        app.invoke_jump_to("original".into());
        state::with(|ui| {
            assert!(ui.media.pending_jump.is_some());
            ui.timeline.model.push(TimelineRow {
                id: "local-id".into(),
                event_id: "original".into(),
                ..TimelineRow::default()
            });
            ui.apply(Event::Pagination {
                room_id: "test".into(),
                state: PaginationState::ReachedStart,
            });
        });
        clock.set(Duration::from_millis(120));
        slint::platform::update_timers_and_animations();
        assert_eq!(app.get_highlight_id(), "local-id");
        app.set_send_name("private.png".into());
        app.set_viewer_open(true);
        let private_dir = tempfile::tempdir()?;
        let path = private_dir.path().to_owned();
        state::with(|ui| {
            ui.media.clipboard_temp = Some(private_dir);
            ui.apply(Event::Session(SessionState::LoggedOut));
        });
        assert!(!path.exists());
        assert!(!app.get_viewer_open());
        assert!(app.get_send_name().is_empty());
        assert!(app.get_highlight_id().is_empty());
        if let Some(backend) = state::take_backend() {
            backend.shutdown()?;
        }
        Ok(())
    }
}

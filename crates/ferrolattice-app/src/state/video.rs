//! The built-in video player of the app: opens the downloaded file with
//! `ferrolattice-video`, shows its frames in the overlay and forwards the
//! controls. Unsupported codecs open in the system's player instead.

use std::{
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use ferrolattice_core::{Command, MediaPurpose};
use ferrolattice_video::{Failure, Frame, Player, Update};
use slint::{ComponentHandle as _, Rgba8Pixel, SharedPixelBuffer, SharedString};

use super::Ui;
use crate::{AppState, platform};

/// Pictures are never larger than this on the longer side.
const MAX_EDGE: u32 = 1280;

#[derive(Default)]
pub struct VideoState {
    /// Message whose file is being fetched.
    waiting: Option<String>,
    /// Message that plays.
    item: Option<String>,
    player: Option<Player>,
    /// Tells updates of an old player from the current one.
    generation: u64,
    slot: Arc<Slot>,
    fullscreen: bool,
}

/// The newest frame, handed from the worker thread to the UI thread. Only one
/// UI update is queued at a time, so a slow UI drops frames instead of piling up.
#[derive(Default)]
struct Slot {
    frame: Mutex<Option<Frame>>,
    queued: AtomicBool,
}

impl VideoState {
    pub fn is_waiting_for(&self, item_id: &str) -> bool {
        self.waiting.as_deref() == Some(item_id)
    }
}

fn pixels(frame: &Frame) -> slint::Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
    buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
    slint::Image::from_rgba8(buffer)
}

pub fn install(app: &AppState<'_>) {
    app.on_video_toggle(|| {
        super::with(Ui::video_toggle);
    });
    app.on_video_seek(|ms| {
        super::with(|ui| ui.video_seek(ms));
    });
    app.on_video_set_volume(|volume| {
        super::with(|ui| ui.video_volume(volume));
    });
    app.on_video_close(|| {
        super::with(Ui::close_video);
    });
    app.on_video_save(|| {
        super::with(Ui::video_save);
    });
    app.on_video_toggle_fullscreen(|| {
        super::with(Ui::video_fullscreen);
    });
}

impl Ui {
    /// A video message was clicked: show the player and fetch the file.
    pub(super) fn open_video(&mut self, room_id: String, item_id: &str, title: SharedString) {
        self.close_video();
        self.video.waiting = Some(item_id.to_owned());
        self.video.item = Some(item_id.to_owned());
        self.app(|a| {
            a.set_video_title(title);
            a.set_video_frame(slint::Image::default());
            a.set_video_position_ms(0);
            a.set_video_duration_ms(0);
            a.set_video_playing(false);
            a.set_video_ended(false);
            a.set_video_loading(true);
            a.set_video_open(true);
        });
        self.send(Command::FetchMedia {
            room_id,
            item_id: item_id.to_owned(),
            purpose: MediaPurpose::Open,
        });
    }

    /// The file of the video being opened arrived (`None`: it failed).
    pub(super) fn video_fetched(&mut self, path: Option<&Path>) {
        self.video.waiting = None;
        let Some(path) = path else {
            self.close_video();
            return;
        };
        self.video.generation += 1;
        let generation = self.video.generation;
        let slot = Arc::clone(&self.video.slot);
        let started = Player::start(path, MAX_EDGE, move |update| {
            deliver(&slot, generation, update);
        });
        match started {
            Ok((player, info)) => {
                self.video.player = Some(player);
                self.app(|a| {
                    a.set_video_duration_ms(i32::try_from(info.duration_ms).unwrap_or(i32::MAX));
                    a.set_video_has_audio(info.has_audio);
                    a.set_video_playing(true);
                });
            }
            Err(failure) => {
                // Another codec or container: the system's player handles it.
                tracing::info!(?failure, "video not playable here, using the system player");
                platform::open_path(path);
                self.close_video();
                if failure == Failure::Unsupported {
                    self.app(|a| a.set_error_code(22));
                }
            }
        }
    }

    pub(super) fn close_video(&mut self) {
        self.video.waiting = None;
        self.video.item = None;
        self.video.generation += 1;
        self.video.player = None;
        *self
            .video
            .slot
            .frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        if self.video.fullscreen {
            self.video.fullscreen = false;
            if let Some(window) = self.window.upgrade() {
                window.window().set_fullscreen(false);
            }
        }
        self.app(|a| {
            a.set_video_open(false);
            a.set_video_loading(false);
            a.set_video_playing(false);
            a.set_video_fullscreen(false);
            a.set_video_frame(slint::Image::default());
            a.set_video_title(SharedString::new());
        });
    }

    fn video_toggle(&mut self) {
        let Some(player) = &self.video.player else {
            return;
        };
        let playing = self
            .window
            .upgrade()
            .is_some_and(|w| w.global::<AppState>().get_video_playing());
        if playing {
            player.pause();
        } else {
            player.play();
        }
        self.app(|a| {
            a.set_video_playing(!playing);
            if !playing {
                a.set_video_ended(false);
            }
        });
    }

    fn video_seek(&mut self, ms: i32) {
        if let Some(player) = &self.video.player {
            player.seek(u64::try_from(ms).unwrap_or(0));
            self.app(|a| {
                a.set_video_position_ms(ms.max(0));
                a.set_video_ended(false);
            });
        }
    }

    fn video_volume(&mut self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        if let Some(player) = &self.video.player {
            player.set_volume(volume);
        }
        self.app(|a| a.set_video_volume(volume));
    }

    fn video_save(&mut self) {
        let Some(item_id) = self.video.item.clone() else {
            return;
        };
        let name = self
            .window
            .upgrade()
            .map(|w| w.global::<AppState>().get_video_title().to_string())
            .unwrap_or_default();
        self.save_item(item_id, name);
    }

    fn video_fullscreen(&mut self) {
        self.video.fullscreen = !self.video.fullscreen;
        let on = self.video.fullscreen;
        if let Some(window) = self.window.upgrade() {
            window.window().set_fullscreen(on);
        }
        self.app(|a| a.set_video_fullscreen(on));
    }

    /// The newest frame of the worker has been queued for the UI thread.
    fn video_frame(&mut self, generation: u64) {
        let frame = self
            .video
            .slot
            .frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.video.slot.queued.store(false, Ordering::Release);
        if generation != self.video.generation {
            return;
        }
        if let Some(frame) = frame {
            let image = pixels(&frame);
            self.app(|a| {
                a.set_video_frame(image);
                a.set_video_loading(false);
            });
        }
    }

    fn video_update(&mut self, generation: u64, update: &Update) {
        if generation != self.video.generation {
            return;
        }
        match update {
            Update::Position(ms) => {
                let ms = i32::try_from(*ms).unwrap_or(i32::MAX);
                self.app(|a| a.set_video_position_ms(ms));
            }
            Update::Ended => self.app(|a| {
                a.set_video_playing(false);
                a.set_video_ended(true);
            }),
            Update::Failed => {
                self.close_video();
                self.app(|a| a.set_error_code(40));
            }
            Update::Frame(_) => {}
        }
    }
}

/// Runs on the worker thread: passes an update on to the UI thread.
fn deliver(slot: &Arc<Slot>, generation: u64, update: Update) {
    match update {
        Update::Frame(frame) => {
            *slot.frame.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame);
            if !slot.queued.swap(true, Ordering::AcqRel) {
                let _ = slint::invoke_from_event_loop(move || {
                    super::with(|ui| ui.video_frame(generation));
                });
            }
        }
        other => {
            let _ = slint::invoke_from_event_loop(move || {
                super::with(|ui| ui.video_update(generation, &other));
            });
        }
    }
}

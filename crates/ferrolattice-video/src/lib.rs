//! A small built-in video player for chat videos: MP4 with H.264 video and
//! AAC-LC audio. No UI code.
//!
//! * Demuxing: `mp4` (reads lazily from the file).
//! * Video: `OpenH264` (BSD-2, built from source), converted to RGBA and
//!   handed to the caller as [`Update::Frame`], never larger than `max_edge`.
//! * Audio: `symphonia`'s AAC decoder and a `cpal` output; the audio clock
//!   (frames the device played) paces the video. Without an output device or
//!   audio track a wall clock takes over.
//!
//! Everything runs on one worker thread. [`Player::start`] checks the file
//! first, so unsupported codecs fail at once ([`Failure::Unsupported`]) and
//! the caller can open the file with the system's player instead.

// Pixel and sample arithmetic casts between integer and float types on purpose.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::many_single_char_names,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

mod audio;
mod engine;
mod source;

use std::{
    path::Path,
    sync::mpsc::{self, Sender},
    thread::{self, JoinHandle},
};

pub use engine::Frame;

/// Why a video cannot be played here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Not an MP4 file, or its codec (for example HEVC or VP9) is not supported.
    Unsupported,
    /// The file could not be opened or is damaged.
    Unreadable,
}

/// Facts about a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    /// The video has a sound track Ferrolattice can play.
    pub has_audio: bool,
}

/// What the player reports to the caller (from the worker thread).
#[derive(Debug)]
pub enum Update {
    /// The picture to show now.
    Frame(Frame),
    /// Playback position in milliseconds (about four times a second).
    Position(u64),
    /// The end was reached; playing again starts from the beginning.
    Ended,
    /// Playback broke down.
    Failed,
}

enum Command {
    Play,
    Pause,
    Seek(u64),
    Volume(f32),
    Stop,
}

/// A running player; dropping it stops playback.
pub struct Player {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// Opens `path` and starts playing. Frames are scaled down to at most
    /// `max_edge` pixels on the longer side. `on_update` is called on the
    /// worker thread.
    ///
    /// # Errors
    ///
    /// [`Failure::Unsupported`] if the file is not an H.264 MP4,
    /// [`Failure::Unreadable`] if it cannot be read.
    pub fn start(
        path: &Path,
        max_edge: u32,
        on_update: impl FnMut(Update) + Send + 'static,
    ) -> Result<(Self, Info), Failure> {
        let engine = engine::Engine::new(path, max_edge)?;
        let info = engine.info();
        let (commands, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("ferrolattice-video".to_owned())
            .spawn(move || engine.run(&receiver, on_update))
            .map_err(|_| Failure::Unreadable)?;
        Ok((
            Self {
                commands,
                thread: Some(thread),
            },
            info,
        ))
    }

    /// Checks that `path` can be played without starting anything.
    ///
    /// # Errors
    ///
    /// See [`Player::start`].
    pub fn probe(path: &Path) -> Result<Info, Failure> {
        engine::Engine::new(path, 1).map(|e| e.info())
    }

    pub fn play(&self) {
        let _ = self.commands.send(Command::Play);
    }

    pub fn pause(&self) {
        let _ = self.commands.send(Command::Pause);
    }

    /// Jumps to `position_ms`.
    pub fn seek(&self, position_ms: u64) {
        let _ = self.commands.send(Command::Seek(position_ms));
    }

    /// Volume from 0.0 to 1.0.
    pub fn set_volume(&self, volume: f32) {
        let _ = self.commands.send(Command::Volume(volume));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

//! Voice message recording and playback as seen from the backend: owns the
//! recorder and the player, reports their progress as events.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use crate::{
    CoreError, Event, UserError, VoiceState,
    audio::{Player, Recorder},
    backend::{EventSink, Task},
    room::RoomHandle,
};

/// How often progress events are sent.
const TICK: Duration = Duration::from_millis(100);

/// Shared state; cloneable so spawned tasks can update it.
#[derive(Clone, Default)]
pub(crate) struct VoiceSession {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Default)]
struct Inner {
    recording: Option<(Recorder, Task)>,
    playing: Option<Playing>,
}

struct Playing {
    item_id: String,
    player: Arc<Player>,
    pcm: Arc<Vec<f32>>,
    speed: f32,
    paused: bool,
    _ticker: Task,
}

impl VoiceSession {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops everything (logout, shutdown).
    pub(crate) fn stop_all(&self) {
        let mut inner = self.lock();
        inner.recording = None;
        inner.playing = None;
    }

    pub(crate) async fn start_recording(&self, events: EventSink) -> Result<(), CoreError> {
        if self.lock().recording.is_some() {
            return Ok(());
        }
        // Playback and recording at once would feed the speakers into the mic.
        self.lock().playing = None;
        let recorder = tokio::task::spawn_blocking(Recorder::start)
            .await
            .map_err(|_| UserError::MicrophoneUnavailable)??;
        let stats = recorder.stats();
        let ticker = Task::spawn(async move {
            loop {
                if !events.emit(Event::VoiceRecording {
                    elapsed_ms: stats.elapsed_ms(),
                    level: stats.level(),
                }) {
                    break;
                }
                tokio::time::sleep(TICK).await;
            }
        });
        self.lock().recording = Some((recorder, ticker));
        Ok(())
    }

    /// Ends the recording. With a `room`, the result is sent.
    pub(crate) async fn stop_recording(
        &self,
        room: Option<(RoomHandle, Option<String>)>,
    ) -> Result<(), CoreError> {
        let Some((recorder, _ticker)) = self.lock().recording.take() else {
            return Ok(());
        };
        let Some((room, reply_to)) = room else {
            return Ok(());
        };
        let recording = tokio::task::spawn_blocking(move || recorder.finish())
            .await
            .map_err(|_| UserError::MicrophoneUnavailable)??;
        room.send_voice(
            recording.ogg,
            recording.duration_ms,
            &recording.waveform,
            reply_to.as_deref(),
        )
        .await
    }

    /// Starts (or resumes) playback of `item_id`.
    pub(crate) async fn play(
        &self,
        room: RoomHandle,
        item_id: String,
        speed: f32,
        events: EventSink,
    ) -> Result<(), CoreError> {
        if let Some(speed_changed) = self.resume(&item_id, speed) {
            if speed_changed {
                self.set_speed(speed, events).await?;
            }
            return Ok(());
        }
        let pcm = Arc::new(room.load_voice(&item_id).await?);
        self.start_player(item_id, pcm, 0, speed, events).await
    }

    /// Resumes a paused or playing message. `Some(speed differs)` if it was
    /// the current one, `None` if a new playback must start.
    fn resume(&self, item_id: &str, speed: f32) -> Option<bool> {
        let mut inner = self.lock();
        let playing = inner.playing.as_mut()?;
        if playing.item_id != item_id || playing.player.is_finished() {
            return None;
        }
        playing.paused = false;
        playing.player.set_paused(false);
        Some((playing.speed - speed).abs() > 0.01)
    }

    async fn start_player(
        &self,
        item_id: String,
        pcm: Arc<Vec<f32>>,
        from_ms: u64,
        speed: f32,
        events: EventSink,
    ) -> Result<(), CoreError> {
        self.lock().playing = None;
        let samples = pcm.clone();
        let player = Arc::new(
            tokio::task::spawn_blocking(move || Player::start(&samples, from_ms, speed))
                .await
                .map_err(|_| UserError::MediaFailed)??,
        );
        let ticker = {
            let player = player.clone();
            let item_id = item_id.clone();
            Task::spawn(async move {
                loop {
                    let finished = player.is_finished();
                    let state = if finished {
                        VoiceState::Finished
                    } else {
                        VoiceState::Playing
                    };
                    if !events.emit(Event::VoicePlayback {
                        item_id: item_id.clone(),
                        state,
                        position_ms: player.position_ms(),
                    }) || finished
                    {
                        break;
                    }
                    tokio::time::sleep(TICK).await;
                }
            })
        };
        self.lock().playing = Some(Playing {
            item_id,
            player,
            pcm,
            speed,
            paused: false,
            _ticker: ticker,
        });
        Ok(())
    }

    pub(crate) fn pause(&self, events: &EventSink) {
        let mut inner = self.lock();
        if let Some(playing) = inner.playing.as_mut() {
            playing.paused = true;
            playing.player.set_paused(true);
            events.emit(Event::VoicePlayback {
                item_id: playing.item_id.clone(),
                state: VoiceState::Paused,
                position_ms: playing.player.position_ms(),
            });
        }
    }

    /// Changes the speed, continuing from the current position.
    pub(crate) async fn set_speed(&self, speed: f32, events: EventSink) -> Result<(), CoreError> {
        let (item_id, pcm, position, paused) = {
            let inner = self.lock();
            let Some(playing) = inner.playing.as_ref() else {
                return Ok(());
            };
            (
                playing.item_id.clone(),
                playing.pcm.clone(),
                playing.player.position_ms(),
                playing.paused,
            )
        };
        self.start_player(item_id, pcm, position, speed, events.clone())
            .await?;
        if paused {
            self.pause(&events);
        }
        Ok(())
    }
}

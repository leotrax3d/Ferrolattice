//! Microphone recording and voice playback on top of `cpal` (ALSA through
//! `PulseAudio` or `PipeWire` on Linux, `WASAPI` on Windows).
//!
//! A `cpal` stream cannot be moved between threads, so every recording and
//! every playback owns a small thread that builds the stream and keeps it
//! alive. The audio callbacks only touch atomics and a mutex-protected buffer.
#![allow(clippy::cast_precision_loss, clippy::used_underscore_binding)]

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cpal::{
    FromSample, SizedSample,
    traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _},
};

use crate::{CoreError, UserError, voice};

/// A finished recording, ready to be sent.
pub(crate) struct Recording {
    /// Ogg Opus file.
    pub ogg: Vec<u8>,
    pub duration_ms: u64,
    pub waveform: Vec<u8>,
}

/// Live values of a recording, shared with the thread that reports them.
pub(crate) struct RecorderStats {
    /// Input level as `f32` bits.
    level: AtomicU32,
    started: Instant,
}

impl RecorderStats {
    /// Input level, 0 to 100.
    pub(crate) fn level(&self) -> u8 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let percent =
            (f32::from_bits(self.level.load(Ordering::Relaxed)) * 100.0).clamp(0.0, 100.0) as u8;
        percent
    }

    pub(crate) fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// A running microphone recording.
pub(crate) struct Recorder {
    stop: Arc<AtomicBool>,
    stats: Arc<RecorderStats>,
    thread: Option<JoinHandle<Vec<f32>>>,
    rate: u32,
}

impl Recorder {
    /// Opens the default microphone and starts recording.
    pub(crate) fn start() -> Result<Self, CoreError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(RecorderStats {
            level: AtomicU32::new(0),
            started: Instant::now(),
        });
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, CoreError>>(1);
        let thread = {
            let stop = stop.clone();
            let stats = stats.clone();
            thread::Builder::new()
                .name("ferrolattice-record".to_owned())
                .spawn(move || record_thread(&stop, &stats, &ready_tx))
                .map_err(|_| UserError::MicrophoneUnavailable)?
        };
        let rate = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| UserError::MicrophoneUnavailable)??;
        Ok(Self {
            stop,
            stats,
            thread: Some(thread),
            rate,
        })
    }

    pub(crate) fn stats(&self) -> Arc<RecorderStats> {
        self.stats.clone()
    }

    /// Stops recording and returns the samples at the device rate, mono.
    fn finish_samples(&mut self) -> Vec<f32> {
        self.stop.store(true, Ordering::Release);
        self.thread
            .take()
            .and_then(|thread| thread.join().ok())
            .unwrap_or_default()
    }

    /// Stops recording and encodes the result. Blocking (encoding takes a
    /// fraction of the recording time).
    pub(crate) fn finish(mut self) -> Result<Recording, CoreError> {
        let raw = self.finish_samples();
        let samples = voice::resample(&raw, self.rate, voice::RATE);
        if samples.len() < voice::RATE as usize / 4 {
            // Under a quarter second: a mis-click, not a message.
            return Err(UserError::MicrophoneUnavailable.into());
        }
        Ok(Recording {
            waveform: voice::waveform(&samples, voice::WAVEFORM_BARS),
            duration_ms: samples.len() as u64 * 1000 / u64::from(voice::RATE),
            ogg: voice::encode_ogg(&samples)?,
        })
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.finish_samples();
    }
}

fn record_thread(
    stop: &AtomicBool,
    stats: &Arc<RecorderStats>,
    ready: &mpsc::SyncSender<Result<u32, CoreError>>,
) -> Vec<f32> {
    let samples = Arc::new(Mutex::new(Vec::<f32>::new()));
    let stream = open_input(&samples, stats);
    let _stream = match stream {
        Ok((stream, rate)) => {
            let _ = ready.send(Ok(rate));
            stream
        }
        Err(error) => {
            let _ = ready.send(Err(error));
            return Vec::new();
        }
    };
    while !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(20));
    }
    drop(_stream);
    let mut guard = samples.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

fn open_input(
    samples: &Arc<Mutex<Vec<f32>>>,
    stats: &Arc<RecorderStats>,
) -> Result<(cpal::Stream, u32), CoreError> {
    let unavailable = |error: &dyn std::fmt::Display| {
        tracing::warn!(%error, "microphone unavailable");
        CoreError::User(UserError::MicrophoneUnavailable)
    };
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or(UserError::MicrophoneUnavailable)?;
    let supported = device.default_input_config().map_err(|e| unavailable(&e))?;
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels()).max(1);
    let config = supported.config();
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => build_input::<f32>(&device, config, channels, samples, stats),
        cpal::SampleFormat::I16 => build_input::<i16>(&device, config, channels, samples, stats),
        cpal::SampleFormat::U16 => build_input::<u16>(&device, config, channels, samples, stats),
        cpal::SampleFormat::I32 => build_input::<i32>(&device, config, channels, samples, stats),
        _ => return Err(UserError::MicrophoneUnavailable.into()),
    }
    .map_err(|e| unavailable(&e))?;
    stream.play().map_err(|e| unavailable(&e))?;
    Ok((stream, rate))
}

fn build_input<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    samples: &Arc<Mutex<Vec<f32>>>,
    stats: &Arc<RecorderStats>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let samples = samples.clone();
    let stats = stats.clone();
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            let mut peak = 0.0_f32;
            let mut guard = samples.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.len() >= voice::MAX_SAMPLES {
                return;
            }
            for frame in data.chunks(channels) {
                #[allow(clippy::cast_precision_loss)]
                let mono = frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>()
                    / frame.len().max(1) as f32;
                peak = peak.max(mono.abs());
                guard.push(mono);
            }
            drop(guard);
            stats
                .level
                .store(peak.min(1.0).to_bits(), Ordering::Relaxed);
        },
        |error| tracing::warn!(%error, "recording stream error"),
        None,
    )
}

/// Playback of one voice message.
pub(crate) struct Player {
    shared: Arc<PlayShared>,
    thread: Option<JoinHandle<()>>,
    /// Where in the message playback started, in milliseconds.
    from_ms: u64,
    speed: f32,
    device_rate: u32,
}

struct PlayShared {
    stop: AtomicBool,
    paused: AtomicBool,
    finished: AtomicBool,
    /// Frames played so far, in device-rate samples of the stretched buffer.
    position: AtomicUsize,
}

impl Player {
    /// Starts playing `pcm` (mono, [`voice::RATE`]) from `from_ms` at `speed`.
    pub(crate) fn start(pcm: &[f32], from_ms: u64, speed: f32) -> Result<Self, CoreError> {
        let from_sample = usize::try_from(from_ms * u64::from(voice::RATE) / 1000)
            .unwrap_or(usize::MAX)
            .min(pcm.len());
        let stretched = voice::change_speed(&pcm[from_sample..], speed);
        let shared = Arc::new(PlayShared {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            position: AtomicUsize::new(0),
        });
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, CoreError>>(1);
        let thread = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("ferrolattice-play".to_owned())
                .spawn(move || play_thread(&shared, &stretched, &ready_tx))
                .map_err(|_| UserError::MediaFailed)?
        };
        let device_rate = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| UserError::MediaFailed)??;
        Ok(Self {
            shared,
            thread: Some(thread),
            from_ms,
            speed,
            device_rate,
        })
    }

    /// Position in the original message, milliseconds.
    pub(crate) fn position_ms(&self) -> u64 {
        let played = self.shared.position.load(Ordering::Relaxed) as u64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let original =
            (played as f64 * 1000.0 / f64::from(self.device_rate) * f64::from(self.speed)) as u64;
        self.from_ms + original
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn play_thread(
    shared: &Arc<PlayShared>,
    stretched: &[f32],
    ready: &mpsc::SyncSender<Result<u32, CoreError>>,
) {
    let (stream, rate) = match open_output(shared, stretched) {
        Ok(opened) => opened,
        Err(error) => {
            let _ = ready.send(Err(error));
            shared.finished.store(true, Ordering::Release);
            return;
        }
    };
    let _ = ready.send(Ok(rate));
    while !shared.stop.load(Ordering::Acquire) && !shared.finished.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
}

fn open_output(
    shared: &Arc<PlayShared>,
    stretched: &[f32],
) -> Result<(cpal::Stream, u32), CoreError> {
    let failed = |error: &dyn std::fmt::Display| {
        tracing::warn!(%error, "audio output unavailable");
        CoreError::User(UserError::MediaFailed)
    };
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or(UserError::MediaFailed)?;
    let supported = device.default_output_config().map_err(|e| failed(&e))?;
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels()).max(1);
    let config = supported.config();
    let buffer: Arc<[f32]> = voice::resample(stretched, voice::RATE, rate).into();
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => build_output::<f32>(&device, config, channels, shared, buffer),
        cpal::SampleFormat::I16 => build_output::<i16>(&device, config, channels, shared, buffer),
        cpal::SampleFormat::U16 => build_output::<u16>(&device, config, channels, shared, buffer),
        cpal::SampleFormat::I32 => build_output::<i32>(&device, config, channels, shared, buffer),
        _ => return Err(UserError::MediaFailed.into()),
    }
    .map_err(|e| failed(&e))?;
    stream.play().map_err(|e| failed(&e))?;
    Ok((stream, rate))
}

fn build_output<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    shared: &Arc<PlayShared>,
    buffer: Arc<[f32]>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let shared = shared.clone();
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            let paused = shared.paused.load(Ordering::Acquire);
            let mut position = shared.position.load(Ordering::Relaxed);
            for frame in out.chunks_mut(channels) {
                let value = if paused || position >= buffer.len() {
                    0.0
                } else {
                    let sample = buffer[position];
                    position += 1;
                    sample
                };
                for slot in frame {
                    *slot = T::from_sample_(value);
                }
            }
            shared.position.store(position, Ordering::Relaxed);
            if position >= buffer.len() {
                shared.finished.store(true, Ordering::Release);
            }
        },
        |error| tracing::warn!(%error, "playback stream error"),
        None,
    )
}

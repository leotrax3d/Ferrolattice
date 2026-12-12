//! Audio output of the player: a `cpal` stream fed from a queue. The number
//! of frames the device has consumed is the playback clock all video frames
//! are synchronized to.
//!
//! A `cpal` stream cannot move between threads, so a small thread owns it.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use cpal::{
    FromSample, SizedSample,
    traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _},
};

pub(crate) struct Shared {
    queue: Mutex<VecDeque<f32>>,
    /// Device frames consumed since the last reset.
    played: AtomicU64,
    /// Playback position (µs) the next consumed frame corresponds to at `played == 0`.
    base_us: AtomicI64,
    paused: AtomicBool,
    volume: AtomicU32,
    stop: AtomicBool,
}

pub(crate) struct AudioOut {
    shared: Arc<Shared>,
    pub rate: u32,
    pub channels: usize,
    thread: Option<JoinHandle<()>>,
}

impl AudioOut {
    /// Opens the default output device; `None` if there is none.
    pub(crate) fn open() -> Option<Self> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            played: AtomicU64::new(0),
            base_us: AtomicI64::new(0),
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(1.0_f32.to_bits()),
            stop: AtomicBool::new(false),
        });
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<(u32, usize)>>(1);
        let thread = {
            let shared = shared.clone();
            thread::Builder::new()
                .name("ferrolattice-video-audio".to_owned())
                .spawn(move || run(&shared, &ready_tx))
                .ok()?
        };
        let (rate, channels) = ready_rx.recv_timeout(Duration::from_secs(5)).ok()??;
        Some(Self {
            shared,
            rate,
            channels,
            thread: Some(thread),
        })
    }

    /// Queued device frames.
    pub(crate) fn queued_frames(&self) -> usize {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
            / self.channels.max(1)
    }

    pub(crate) fn push(&self, samples: &[f32]) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(samples.iter().copied());
    }

    /// Drops everything queued and restarts the clock at `position_us`.
    pub(crate) fn reset(&self, position_us: i64) {
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        queue.clear();
        self.shared.played.store(0, Ordering::Relaxed);
        self.shared.base_us.store(position_us, Ordering::Relaxed);
    }

    /// Playback position in µs: what the device has played.
    #[allow(clippy::cast_possible_wrap, clippy::cast_precision_loss)]
    pub(crate) fn position_us(&self) -> i64 {
        let played = self.shared.played.load(Ordering::Relaxed);
        let elapsed = (played as f64 * 1_000_000.0 / f64::from(self.rate)) as i64;
        self.shared.base_us.load(Ordering::Relaxed) + elapsed
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }

    pub(crate) fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(shared: &Arc<Shared>, ready: &mpsc::SyncSender<Option<(u32, usize)>>) {
    let Some((stream, rate, channels)) = open_stream(shared) else {
        let _ = ready.send(None);
        return;
    };
    let _ = ready.send(Some((rate, channels)));
    while !shared.stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
}

fn open_stream(shared: &Arc<Shared>) -> Option<(cpal::Stream, u32, usize)> {
    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let supported = device
        .default_output_config()
        .inspect_err(|error| tracing::warn!(%error, "audio output unavailable"))
        .ok()?;
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels()).max(1);
    let config = supported.config();
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => build::<f32>(&device, config, channels, shared),
        cpal::SampleFormat::I16 => build::<i16>(&device, config, channels, shared),
        cpal::SampleFormat::U16 => build::<u16>(&device, config, channels, shared),
        cpal::SampleFormat::I32 => build::<i32>(&device, config, channels, shared),
        _ => return None,
    }
    .inspect_err(|error| tracing::warn!(%error, "audio output unavailable"))
    .ok()?;
    stream.play().ok()?;
    Some((stream, rate, channels))
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    shared: &Arc<Shared>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let shared = shared.clone();
    device.build_output_stream(
        config,
        move |out: &mut [T], _| {
            let volume = f32::from_bits(shared.volume.load(Ordering::Relaxed));
            let paused = shared.paused.load(Ordering::Acquire);
            let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            let mut consumed = 0_u64;
            for frame in out.chunks_mut(channels) {
                let available = !paused && queue.len() >= channels;
                for slot in frame.iter_mut() {
                    let value = if available {
                        queue.pop_front().unwrap_or(0.0) * volume
                    } else {
                        0.0
                    };
                    *slot = T::from_sample_(value);
                }
                if available {
                    consumed += 1;
                }
            }
            shared.played.fetch_add(consumed, Ordering::Relaxed);
            drop(queue);
        },
        |error| tracing::warn!(%error, "video audio stream error"),
        None,
    )
}

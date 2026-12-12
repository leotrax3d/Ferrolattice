//! The worker: demux, decode, pace and present.

use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use openh264::{
    OpenH264API,
    decoder::{Decoder, DecoderConfig, Flush},
    formats::YUVSource as _,
};
use symphonia_codec_aac::AacDecoder;
use symphonia_core::{
    audio::SampleBuffer,
    codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder as _, DecoderOptions},
    formats::Packet,
};

use crate::{
    Command, Failure, Info, Update,
    audio::AudioOut,
    source::{Sample, Source, to_annex_b},
};

/// One picture, RGBA with straight alpha (always opaque).
#[derive(Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Audio decoded this far ahead of the playback position.
const AUDIO_AHEAD_MS: u64 = 500;
const POSITION_INTERVAL: Duration = Duration::from_millis(250);

/// Resamples interleaved stereo to the device rate (linear interpolation,
/// continuous across packets).
struct Resampler {
    step: f64,
    position: f64,
    previous: [f32; 2],
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        Self {
            step: f64::from(from) / f64::from(to.max(1)),
            position: 0.0,
            previous: [0.0; 2],
        }
    }

    /// `input` holds L/R pairs; appends device frames to `out` with
    /// `channels` samples each.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn run(&mut self, input: &[[f32; 2]], channels: usize, out: &mut Vec<f32>) {
        let mut push = |frame: [f32; 2]| match channels {
            1 => out.push(f32::midpoint(frame[0], frame[1])),
            n => {
                out.extend_from_slice(&frame);
                out.extend(std::iter::repeat_n(0.0, n - 2));
            }
        };
        if (self.step - 1.0).abs() < 1e-9 {
            for frame in input {
                push(*frame);
            }
            return;
        }
        // `position` counts input frames relative to `previous` (index -1).
        while (self.position.floor() as usize) < input.len() {
            let index = self.position.floor() as usize;
            let fraction = (self.position - self.position.floor()) as f32;
            let a = if index == 0 {
                self.previous
            } else {
                input[index - 1]
            };
            let b = input[index];
            push([
                a[0] + (b[0] - a[0]) * fraction,
                a[1] + (b[1] - a[1]) * fraction,
            ]);
            self.position += self.step;
        }
        self.position -= input.len() as f64;
        if let Some(last) = input.last() {
            self.previous = *last;
        }
    }
}

struct AudioPipeline {
    out: AudioOut,
    decoder: AacDecoder,
    resampler: Resampler,
    source_rate: u32,
    eof: bool,
    scratch: Vec<f32>,
}

/// Playback clock: the audio device while there is audio, else wall time.
struct Clock {
    base_us: i64,
    since: Option<Instant>,
}

impl Clock {
    fn wall_us(&self) -> i64 {
        self.base_us
            + self.since.map_or(0, |s| {
                i64::try_from(s.elapsed().as_micros()).unwrap_or(i64::MAX)
            })
    }
}

pub(crate) struct Engine {
    source: Source,
    decoder: Decoder,
    audio: Option<AudioPipeline>,
    clock: Clock,
    max_edge: u32,
    annex_b: Vec<u8>,
    pending: BinaryHeap<Reverse<i64>>,
    paused: bool,
    ended: bool,
    video_done: bool,
    /// Frames before this time (after a seek) are decoded but not shown.
    skip_until_us: i64,
    /// Show the next frame at once (after a seek, even when paused).
    show_next: bool,
    last_position: Instant,
}

fn new_decoder() -> Result<Decoder, Failure> {
    let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
    Decoder::with_api_config(OpenH264API::from_source(), config).map_err(|_| Failure::Unsupported)
}

impl Engine {
    pub(crate) fn new(path: &Path, max_edge: u32) -> Result<Self, Failure> {
        let source = Source::open(path)?;
        let decoder = new_decoder()?;
        Ok(Self {
            source,
            decoder,
            audio: None,
            clock: Clock {
                base_us: 0,
                since: None,
            },
            max_edge: max_edge.max(64),
            annex_b: Vec::new(),
            pending: BinaryHeap::new(),
            paused: false,
            ended: false,
            video_done: false,
            skip_until_us: 0,
            show_next: false,
            last_position: Instant::now(),
        })
    }

    pub(crate) fn info(&self) -> Info {
        Info {
            width: self.source.video_info.width,
            height: self.source.video_info.height,
            duration_ms: u64::try_from(self.source.duration_us / 1000).unwrap_or(0),
            has_audio: self.source.audio.is_some(),
        }
    }

    fn open_audio(&mut self) {
        let Some((_, info)) = self.source.audio.as_ref() else {
            return;
        };
        let mut params = CodecParameters::new();
        params
            .for_codec(CODEC_TYPE_AAC)
            .with_sample_rate(info.sample_rate)
            .with_extra_data(Box::new(info.config));
        let rate = info.sample_rate;
        let Ok(decoder) = AacDecoder::try_new(&params, &DecoderOptions::default()) else {
            self.source.audio = None;
            return;
        };
        let Some(out) = AudioOut::open() else {
            return;
        };
        self.audio = Some(AudioPipeline {
            resampler: Resampler::new(rate, out.rate),
            out,
            decoder,
            source_rate: rate,
            eof: false,
            scratch: Vec::new(),
        });
    }

    pub(crate) fn run(mut self, commands: &Receiver<Command>, mut on_update: impl FnMut(Update)) {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            self.open_audio();
            self.resume();
            self.main_loop(commands, &mut on_update);
        }));
        if outcome.is_err() {
            tracing::warn!("the video decoder crashed");
            on_update(Update::Failed);
        }
    }

    // ---- clock ----

    fn now_us(&self) -> i64 {
        match &self.audio {
            Some(a) if !(a.eof && a.out.queued_frames() == 0) => a.out.position_us(),
            Some(a) => a.out.position_us().max(self.clock.wall_us()),
            None => self.clock.wall_us(),
        }
    }

    fn resume(&mut self) {
        self.paused = false;
        self.clock.since = Some(Instant::now());
        if let Some(a) = &self.audio {
            a.out.set_paused(false);
        }
    }

    fn pause(&mut self) {
        if self.paused {
            return;
        }
        self.clock.base_us = self.clock.wall_us();
        self.clock.since = None;
        self.paused = true;
        if let Some(a) = &self.audio {
            a.out.set_paused(true);
        }
    }

    // ---- commands ----

    /// Returns false when the player should stop.
    fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Stop => return false,
            Command::Pause => self.pause(),
            Command::Play => {
                if self.ended {
                    self.seek_to(0);
                }
                if self.paused {
                    // The wall clock continues from the audio position.
                    self.clock.base_us = self.now_us();
                    self.resume();
                }
            }
            Command::Volume(v) => {
                if let Some(a) = &self.audio {
                    a.out.set_volume(v);
                }
            }
            Command::Seek(ms) => {
                self.seek_to(i64::try_from(ms.saturating_mul(1000)).unwrap_or(i64::MAX));
            }
        }
        true
    }

    fn seek_to(&mut self, target_us: i64) {
        let target_us = target_us.clamp(0, self.source.duration_us.max(0));
        self.source.seek(target_us);
        if let Ok(decoder) = new_decoder() {
            self.decoder = decoder;
        }
        self.pending.clear();
        self.skip_until_us = target_us;
        self.show_next = true;
        self.ended = false;
        self.video_done = false;
        self.clock.base_us = target_us;
        if self.paused {
            self.clock.since = None;
        } else {
            self.clock.since = Some(Instant::now());
        }
        if let Some(a) = self.audio.as_mut() {
            a.out.reset(target_us);
            a.eof = false;
            a.resampler = Resampler::new(a.source_rate, a.out.rate);
        }
    }

    // ---- main loop ----

    fn main_loop(&mut self, commands: &Receiver<Command>, on_update: &mut impl FnMut(Update)) {
        loop {
            // Idle: paused (and nothing to show) or finished.
            while (self.paused && !self.show_next) || self.ended {
                match commands.recv_timeout(Duration::from_millis(20)) {
                    Ok(command) => {
                        if !self.handle(command) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                self.report_position(on_update);
            }
            if !self.drain_commands(commands) {
                return;
            }
            self.feed_audio();
            if self.video_done {
                if !self.finish_video(commands, on_update) {
                    return;
                }
                continue;
            }
            match self.source.read_video() {
                Some(sample) => {
                    if !self.decode_and_present(&sample, commands, on_update) {
                        return;
                    }
                }
                None => self.video_done = true,
            }
            self.report_position(on_update);
        }
    }

    fn drain_commands(&mut self, commands: &Receiver<Command>) -> bool {
        loop {
            match commands.try_recv() {
                Ok(command) => {
                    if !self.handle(command) {
                        return false;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return true,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return false,
            }
        }
    }

    fn report_position(&mut self, on_update: &mut impl FnMut(Update)) {
        if self.last_position.elapsed() >= POSITION_INTERVAL {
            self.last_position = Instant::now();
            let ms = (self.now_us().max(0) / 1000).min(self.source.duration_us / 1000);
            on_update(Update::Position(u64::try_from(ms).unwrap_or(0)));
        }
    }

    /// After the last sample: show the frames the decoder still holds, wait
    /// for the end and report it.
    fn finish_video(
        &mut self,
        commands: &Receiver<Command>,
        on_update: &mut impl FnMut(Update),
    ) -> bool {
        let rest: Vec<Frame> = match self.decoder.flush_remaining() {
            Ok(frames) => frames
                .iter()
                .map(|yuv| to_frame(yuv, self.max_edge))
                .collect(),
            Err(_) => Vec::new(),
        };
        for frame in rest {
            let Some(Reverse(pts)) = self.pending.pop() else {
                break;
            };
            if !self.present(pts, frame, commands, on_update) {
                return false;
            }
        }
        // Let the sound finish (a seek here reopens the video).
        while self
            .audio
            .as_ref()
            .is_some_and(|a| !a.eof || a.out.queued_frames() > 0)
        {
            if !self.drain_commands(commands) {
                return false;
            }
            if !self.video_done {
                return true;
            }
            if !self.paused {
                self.feed_audio();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.ended = true;
        self.pause();
        on_update(Update::Position(
            u64::try_from(self.source.duration_us / 1000).unwrap_or(0),
        ));
        on_update(Update::Ended);
        true
    }

    fn decode_and_present(
        &mut self,
        sample: &Sample,
        commands: &Receiver<Command>,
        on_update: &mut impl FnMut(Update),
    ) -> bool {
        to_annex_b(sample, &self.source.video_info, &mut self.annex_b);
        self.pending.push(Reverse(sample.pts_us));
        let frame = match self.decoder.decode(&self.annex_b) {
            Ok(Some(yuv)) => Some(to_frame(&yuv, self.max_edge)),
            Ok(None) => None,
            Err(error) => {
                tracing::debug!(%error, "undecodable frame skipped");
                None
            }
        };
        match (frame, self.pending.len()) {
            (Some(frame), n) if n > 0 => {
                let Some(Reverse(pts)) = self.pending.pop() else {
                    return true;
                };
                self.present(pts, frame, commands, on_update)
            }
            _ => true,
        }
    }

    /// Waits until `pts` is due (feeding audio and obeying commands) and
    /// hands the frame out.
    fn present(
        &mut self,
        pts_us: i64,
        frame: Frame,
        commands: &Receiver<Command>,
        on_update: &mut impl FnMut(Update),
    ) -> bool {
        if pts_us < self.skip_until_us {
            return true;
        }
        let seeked = self.skip_until_us;
        loop {
            if !self.drain_commands(commands) {
                return false;
            }
            if self.skip_until_us != seeked {
                // Seeked while waiting: this frame is stale.
                return true;
            }
            if self.show_next {
                self.show_next = false;
                break;
            }
            if !self.paused && self.now_us() + 4_000 >= pts_us {
                break;
            }
            self.feed_audio();
            self.report_position(on_update);
            match commands.recv_timeout(Duration::from_millis(4)) {
                Ok(command) => {
                    if !self.handle(command) {
                        return false;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
        on_update(Update::Frame(frame));
        true
    }

    // ---- audio ----

    fn feed_audio(&mut self) {
        let Some(audio) = self.audio.as_mut() else {
            return;
        };
        let ahead = usize::try_from(u64::from(audio.out.rate) * AUDIO_AHEAD_MS / 1000)
            .unwrap_or(usize::MAX);
        while !audio.eof && audio.out.queued_frames() < ahead {
            let Some(sample) = self.source.read_audio() else {
                audio.eof = true;
                break;
            };
            decode_audio(audio, &sample);
        }
    }
}

fn decode_audio(audio: &mut AudioPipeline, sample: &Sample) {
    let packet = Packet::new_from_slice(
        0,
        u64::try_from(sample.dts_us).unwrap_or(0),
        u64::try_from(sample.duration_us).unwrap_or(0),
        &sample.bytes,
    );
    let Ok(buffer) = audio.decoder.decode(&packet) else {
        return;
    };
    let spec = *buffer.spec();
    let channels = spec.channels.count().max(1);
    let mut samples = SampleBuffer::<f32>::new(buffer.capacity() as u64, spec);
    samples.copy_interleaved_ref(buffer);
    let stereo: Vec<[f32; 2]> = samples
        .samples()
        .chunks_exact(channels)
        .map(|f| [f[0], f.get(1).copied().unwrap_or(f[0])])
        .collect();
    audio.scratch.clear();
    audio
        .resampler
        .run(&stereo, audio.out.channels, &mut audio.scratch);
    audio.out.push(&audio.scratch);
}

// ---- picture conversion ----

#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn to_frame(yuv: &openh264::decoder::DecodedYUV<'_>, max_edge: u32) -> Frame {
    let (width, height) = yuv.dimensions();
    let longest = u32::try_from(width.max(height)).unwrap_or(u32::MAX);
    if longest <= max_edge {
        let mut rgba = vec![0_u8; width * height * 4];
        yuv.write_rgba8(&mut rgba);
        return Frame {
            width: width as u32,
            height: height as u32,
            rgba,
        };
    }
    // Too big: take every n-th pixel (BT.709, limited range).
    let n = longest.div_ceil(max_edge) as usize;
    let (out_w, out_h) = ((width / n).max(1), (height / n).max(1));
    let (stride_y, stride_u, stride_v) = yuv.strides();
    let mut rgba = Vec::with_capacity(out_w * out_h * 4);
    for oy in 0..out_h {
        let y = oy * n;
        for ox in 0..out_w {
            let x = ox * n;
            let luma = i32::from(yuv.y()[y * stride_y + x]) - 16;
            let u = i32::from(yuv.u()[(y / 2) * stride_u + x / 2]) - 128;
            let v = i32::from(yuv.v()[(y / 2) * stride_v + x / 2]) - 128;
            let c = 298 * luma;
            let r = (c + 459 * v + 128) >> 8;
            let g = (c - 55 * u - 136 * v + 128) >> 8;
            let b = (c + 541 * u + 128) >> 8;
            rgba.extend_from_slice(&[
                r.clamp(0, 255) as u8,
                g.clamp(0, 255) as u8,
                b.clamp(0, 255) as u8,
                255,
            ]);
        }
    }
    Frame {
        width: out_w as u32,
        height: out_h as u32,
        rgba,
    }
}

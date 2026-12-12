//! MP4 demuxing. Samples are read lazily from the file, one at a time, so a
//! long video never sits in memory.

use std::{fs::File, io::BufReader, path::Path};

use mp4::{AudioObjectType, MediaType, Mp4Reader};

use crate::Failure;

/// What the container says about the first H.264 and AAC track.
pub(crate) struct Track {
    pub id: u32,
    count: u32,
    timescale: u32,
    /// Next sample to read (1-based).
    next: u32,
}

pub(crate) struct Sample {
    /// Decode time in µs.
    pub dts_us: i64,
    /// Presentation time in µs.
    pub pts_us: i64,
    pub duration_us: i64,
    pub sync: bool,
    pub bytes: Vec<u8>,
}

pub(crate) struct VideoInfo {
    pub width: u32,
    pub height: u32,
    /// Bytes per NAL length prefix.
    pub nal_length: usize,
    /// SPS and PPS as Annex B.
    pub header: Vec<u8>,
}

pub(crate) struct AudioInfo {
    pub sample_rate: u32,
    /// `AudioSpecificConfig` for the AAC decoder.
    pub config: [u8; 2],
}

pub(crate) struct Source {
    reader: Mp4Reader<BufReader<File>>,
    pub video: Track,
    pub video_info: VideoInfo,
    /// Sync sample numbers (1-based); empty if every sample is a sync sample.
    sync: Vec<u32>,
    pub audio: Option<(Track, AudioInfo)>,
    pub duration_us: i64,
}

const SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

fn to_us(ticks: i64, timescale: u32) -> i64 {
    ticks.saturating_mul(1_000_000) / i64::from(timescale.max(1))
}

impl Source {
    pub(crate) fn open(path: &Path) -> Result<Self, Failure> {
        let file = File::open(path).map_err(|_| Failure::Unreadable)?;
        let size = file.metadata().map_err(|_| Failure::Unreadable)?.len();
        let reader =
            Mp4Reader::read_header(BufReader::new(file), size).map_err(|_| Failure::Unsupported)?;
        let mut ids: Vec<u32> = reader.tracks().keys().copied().collect();
        ids.sort_unstable();
        let video_id = ids
            .iter()
            .copied()
            .find(|id| {
                reader
                    .tracks()
                    .get(id)
                    .is_some_and(|t| t.media_type().is_ok_and(|m| m == MediaType::H264))
            })
            .ok_or(Failure::Unsupported)?;
        let video_track = reader.tracks().get(&video_id).ok_or(Failure::Unsupported)?;
        let avc = video_track
            .trak
            .mdia
            .minf
            .stbl
            .stsd
            .avc1
            .as_ref()
            .ok_or(Failure::Unsupported)?;
        let mut header = Vec::new();
        for nal in avc
            .avcc
            .sequence_parameter_sets
            .iter()
            .chain(&avc.avcc.picture_parameter_sets)
        {
            header.extend_from_slice(&[0, 0, 0, 1]);
            header.extend_from_slice(&nal.bytes);
        }
        let video_info = VideoInfo {
            width: u32::from(video_track.width()),
            height: u32::from(video_track.height()),
            nal_length: usize::from(avc.avcc.length_size_minus_one & 3) + 1,
            header,
        };
        let sync = video_track
            .trak
            .mdia
            .minf
            .stbl
            .stss
            .as_ref()
            .map(|s| s.entries.clone())
            .unwrap_or_default();
        let video = Track {
            id: video_id,
            count: video_track.sample_count(),
            timescale: video_track.timescale(),
            next: 1,
        };
        let audio = ids.iter().copied().find_map(|id| {
            let track = reader.tracks().get(&id)?;
            if track.media_type().ok()? != MediaType::AAC
                || track.audio_profile().ok()? != AudioObjectType::AacLowComplexity
            {
                return None;
            }
            let esds = track
                .trak
                .mdia
                .minf
                .stbl
                .stsd
                .mp4a
                .as_ref()?
                .esds
                .as_ref()?;
            let specific = &esds.es_desc.dec_config.dec_specific;
            let rate = *SAMPLE_RATES.get(usize::from(specific.freq_index))?;
            // AudioSpecificConfig: 5 bits object type, 4 bits rate index, 4 bits channels.
            let config = [
                (specific.profile << 3) | (specific.freq_index >> 1),
                ((specific.freq_index & 1) << 7) | (specific.chan_conf << 3),
            ];
            Some((
                Track {
                    id,
                    count: track.sample_count(),
                    timescale: track.timescale(),
                    next: 1,
                },
                AudioInfo {
                    sample_rate: rate,
                    config,
                },
            ))
        });
        let duration_us = i64::try_from(reader.duration().as_micros()).unwrap_or(i64::MAX);
        Ok(Self {
            reader,
            video,
            video_info,
            sync,
            audio,
            duration_us,
        })
    }

    fn read(&mut self, audio: bool) -> Option<Sample> {
        loop {
            let track = if audio {
                &mut self.audio.as_mut()?.0
            } else {
                &mut self.video
            };
            if track.next > track.count {
                return None;
            }
            let (id, number, timescale) = (track.id, track.next, track.timescale);
            track.next += 1;
            match self.reader.read_sample(id, number) {
                Ok(Some(sample)) => {
                    let dts = i64::try_from(sample.start_time).unwrap_or(i64::MAX);
                    return Some(Sample {
                        dts_us: to_us(dts, timescale),
                        pts_us: to_us(dts + i64::from(sample.rendering_offset), timescale),
                        duration_us: to_us(i64::from(sample.duration), timescale),
                        sync: sample.is_sync,
                        bytes: sample.bytes.to_vec(),
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "unreadable sample");
                    return None;
                }
            }
        }
    }

    pub(crate) fn read_video(&mut self) -> Option<Sample> {
        self.read(false)
    }

    pub(crate) fn read_audio(&mut self) -> Option<Sample> {
        self.read(true)
    }

    fn time_of(&mut self, audio: bool, number: u32) -> Option<i64> {
        let (id, timescale) = if audio {
            let track = &self.audio.as_ref()?.0;
            (track.id, track.timescale)
        } else {
            (self.video.id, self.video.timescale)
        };
        let sample = self.reader.read_sample(id, number).ok()??;
        Some(to_us(
            i64::try_from(sample.start_time).unwrap_or(i64::MAX),
            timescale,
        ))
    }

    /// Positions the readers at `target_us`: the video at the sync sample at
    /// or before it, the audio at the sample at or before it.
    pub(crate) fn seek(&mut self, target_us: i64) {
        // Video: binary search among the sync samples.
        let candidates: Vec<u32> = if self.sync.is_empty() {
            (1..=self.video.count).collect()
        } else {
            self.sync.clone()
        };
        let (mut low, mut high) = (0_usize, candidates.len());
        while low < high {
            let mid = low + (high - low) / 2;
            match self.time_of(false, candidates[mid]) {
                Some(t) if t <= target_us => low = mid + 1,
                _ => high = mid,
            }
        }
        self.video.next = candidates.get(low.saturating_sub(1)).copied().unwrap_or(1);
        // Audio: binary search among all samples.
        if let Some(count) = self.audio.as_ref().map(|a| a.0.count) {
            let (mut low, mut high) = (1_u32, count + 1);
            while low < high {
                let mid = low + (high - low) / 2;
                match self.time_of(true, mid) {
                    Some(t) if t <= target_us => low = mid + 1,
                    _ => high = mid,
                }
            }
            if let Some((track, _)) = self.audio.as_mut() {
                track.next = low.saturating_sub(1).max(1);
            }
        }
    }
}

/// Converts one MP4 sample (length-prefixed NAL units) to Annex B into `out`.
/// On sync samples the SPS and PPS go first.
pub(crate) fn to_annex_b(sample: &Sample, info: &VideoInfo, out: &mut Vec<u8>) {
    out.clear();
    if sample.sync {
        out.extend_from_slice(&info.header);
    }
    let mut rest = sample.bytes.as_slice();
    while rest.len() > info.nal_length {
        let (prefix, tail) = rest.split_at(info.nal_length);
        let size = prefix
            .iter()
            .fold(0_usize, |n, b| (n << 8) | usize::from(*b));
        if size == 0 || size > tail.len() {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&tail[..size]);
        rest = &tail[size..];
    }
}

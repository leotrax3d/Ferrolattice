//! Voice message signal processing: waveform, resampling, Opus/Ogg coding and
//! speed change. Pure functions on mono `f32` samples, no audio device here
//! (see `audio.rs` for that).
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::similar_names
)]

use opus_pure::{
    Application, MAX_PACKET_BYTES, MAX_PACKET_SAMPLES, OggOpusReader, OggOpusWriter, OpusEncoder,
    OpusHead, OpusTags, Trim,
};

use crate::{CoreError, UserError};

/// Sample rate of encoded voice messages and of decoded playback buffers.
pub(crate) const RATE: u32 = 48_000;
/// Bars in the waveform sent with a voice message.
pub(crate) const WAVEFORM_BARS: usize = 64;
/// Opus bit rate; plenty for speech.
const BITRATE: i32 = 32_000;
/// Samples per 20 ms frame at [`RATE`].
const FRAME: usize = (RATE / 50) as usize;
/// Longest recording (10 minutes) so memory stays bounded.
pub(crate) const MAX_SAMPLES: usize = RATE as usize * 600;

fn opus_error(error: &opus_pure::Error) -> CoreError {
    tracing::warn!(%error, "opus coding failed");
    UserError::MediaFailed.into()
}

/// Loudness over time: `bars` values from 0 to 255, each the RMS of an equal
/// slice of `samples`, scaled so that the loudest bar is 255 (quiet
/// recordings still show a readable waveform).
#[must_use]
// Values are clamped to 0..=255 before the cast.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub(crate) fn waveform(samples: &[f32], bars: usize) -> Vec<u8> {
    if samples.is_empty() || bars == 0 {
        return vec![0; bars];
    }
    let levels: Vec<f32> = (0..bars)
        .map(|i| {
            let from = i * samples.len() / bars;
            let to = ((i + 1) * samples.len() / bars)
                .max(from + 1)
                .min(samples.len());
            let slice = &samples[from.min(to - 1)..to];
            let energy: f32 = slice.iter().map(|s| s * s).sum();
            (energy / slice.len() as f32).sqrt()
        })
        .collect();
    let peak = levels.iter().copied().fold(0.0_f32, f32::max);
    if peak <= f32::EPSILON {
        return vec![0; bars];
    }
    levels
        .iter()
        // The square root evens out the difference between loud and quiet.
        .map(|level| ((level / peak).sqrt() * 255.0).round().clamp(0.0, 255.0) as u8)
        .collect()
}

/// Linear resampling; good enough for speech.
#[must_use]
// Sample positions stay far below 2^52 and are non-negative.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub(crate) fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() || from == 0 || to == 0 {
        return input.to_vec();
    }
    let length = (input.len() as u64 * u64::from(to) / u64::from(from)) as usize;
    let step = f64::from(from) / f64::from(to);
    (0..length)
        .map(|i| {
            let position = i as f64 * step;
            let index = position as usize;
            let fraction = (position - index as f64) as f32;
            let a = input[index.min(input.len() - 1)];
            let b = input[(index + 1).min(input.len() - 1)];
            a + (b - a) * fraction
        })
        .collect()
}

/// Encodes mono samples at [`RATE`] as Ogg Opus (RFC 7845), gapless.
///
/// # Errors
///
/// Fails if the encoder rejects its input.
pub(crate) fn encode_ogg(samples: &[f32]) -> Result<Vec<u8>, CoreError> {
    let mut encoder =
        OpusEncoder::new(RATE as i32, 1, Application::Voip).map_err(|e| opus_error(&e))?;
    encoder.bitrate_bps = BITRATE;
    let mut tags = OpusTags::new();
    tags.push("ENCODER", "Ferrolattice")
        .map_err(|e| opus_error(&e))?;
    let head = OpusHead::for_encoder(&encoder, RATE);
    let lookahead = head.pre_skip as usize;
    let total = samples.len();
    let frames = (total + lookahead).div_ceil(FRAME).max(1);
    let final_granule = u64::from(head.pre_skip) + total as u64;

    let mut writer =
        OggOpusWriter::with_tags(Vec::new(), head, tags).map_err(|e| opus_error(&e))?;
    let mut packet = vec![0u8; MAX_PACKET_BYTES];
    let mut block = vec![0.0_f32; FRAME];
    for i in 0..frames {
        let start = (i * FRAME).min(total);
        let end = (start + FRAME).min(total);
        block[..end - start].copy_from_slice(&samples[start..end]);
        block[end - start..].fill(0.0);
        let n = encoder
            .encode(&block, FRAME, &mut packet)
            .map_err(|e| opus_error(&e))?;
        if i + 1 == frames {
            let written = u64::try_from(writer.granule()).unwrap_or(0);
            let duration = final_granule.saturating_sub(written).max(1);
            writer
                .write_packet_with_duration(&packet[..n], u32::try_from(duration).unwrap_or(1))
                .map_err(|e| opus_error(&e))?;
        } else {
            writer
                .write_packet(&packet[..n])
                .map_err(|e| opus_error(&e))?;
        }
    }
    writer.finish().map_err(|e| opus_error(&e))
}

/// Decodes an Ogg Opus file to mono samples at [`RATE`].
///
/// # Errors
///
/// Fails if the data is not valid Ogg Opus.
pub(crate) fn decode_ogg(bytes: &[u8]) -> Result<Vec<f32>, CoreError> {
    let mut reader = OggOpusReader::new(std::io::Cursor::new(bytes)).map_err(|e| opus_error(&e))?;
    let head = reader.head().clone();
    let channels = usize::from(head.channel_count).max(1);
    let mut decoder = head.decoder(RATE as i32).map_err(|e| opus_error(&e))?;
    let mut trim = Trim::new(&head, RATE as i32, channels).map_err(|e| opus_error(&e))?;
    let mut out = Vec::new();
    let mut pcm = vec![0.0_f32; MAX_PACKET_SAMPLES * channels];
    while let Some(packet) = reader.read_packet().map_err(|e| opus_error(&e))? {
        let frames = decoder
            .decode(&packet.data, MAX_PACKET_SAMPLES, &mut pcm)
            .map_err(|e| opus_error(&e))?;
        let decoded = &pcm[..frames * channels];
        let kept = trim.keep(&packet, decoded);
        for frame in kept.chunks_exact(channels) {
            #[allow(clippy::cast_precision_loss)]
            out.push(frame.iter().sum::<f32>() / channels as f32);
        }
        if out.len() > MAX_SAMPLES {
            break;
        }
    }
    Ok(out)
}

/// Changes the speed by `speed` (1.0, 1.5, 2.0) without changing the pitch:
/// waveform-similarity overlap-add. The result is `len / speed` long.
#[must_use]
// Grain positions are small non-negative numbers.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub(crate) fn change_speed(input: &[f32], speed: f32) -> Vec<f32> {
    if (speed - 1.0).abs() < 0.01 || input.len() < 4 * FRAME || speed <= 0.0 {
        return input.to_vec();
    }
    // 40 ms grains with 50 % overlap; the analysis hop is `speed` times longer.
    let grain = 2 * FRAME;
    let hop_out = grain / 2;
    let hop_in = hop_out as f32 * speed;
    let search = 240_usize; // +-5 ms around the ideal position
    let window: Vec<f32> = (0..grain)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / grain as f32).cos())
        .collect();
    let out_len = (input.len() as f32 / speed) as usize;
    let mut out = vec![0.0_f32; out_len + grain];
    let mut norm = vec![0.0_f32; out_len + grain];
    let mut previous: Option<usize> = None;
    let mut n = 0_usize;
    loop {
        let out_pos = n * hop_out;
        if out_pos >= out_len {
            break;
        }
        let ideal = (n as f32 * hop_in) as usize;
        let mut position = ideal.min(input.len().saturating_sub(grain));
        if let Some(prev) = previous {
            // Continue where the previous grain would naturally go on.
            let natural = prev + hop_out;
            if natural + grain <= input.len() {
                let from = ideal.saturating_sub(search);
                let to = (ideal + search).min(input.len().saturating_sub(grain));
                let mut best = (f32::MIN, position);
                // Coarse search (every 4th sample) is enough for speech.
                let mut candidate = from;
                while candidate <= to {
                    let score: f32 = (0..hop_out)
                        .step_by(4)
                        .map(|i| input[natural + i] * input[candidate + i])
                        .sum();
                    if score > best.0 {
                        best = (score, candidate);
                    }
                    candidate += 4;
                }
                position = best.1;
            }
        }
        if position + grain > input.len() {
            break;
        }
        for i in 0..grain {
            out[out_pos + i] += input[position + i] * window[i];
            norm[out_pos + i] += window[i];
        }
        previous = Some(position);
        n += 1;
    }
    out.truncate(out_len);
    for (sample, weight) in out.iter_mut().zip(&norm) {
        if *weight > 1e-3 {
            *sample /= weight;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::cast_precision_loss)]
    fn tone(seconds: f32, hz: f32, amplitude: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|i| amplitude * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin())
            .collect()
    }

    #[test]
    fn waveform_is_normalized_and_sized() {
        let mut samples = tone(1.0, 220.0, 0.05);
        samples.extend(tone(1.0, 220.0, 0.5));
        let bars = waveform(&samples, 64);
        assert_eq!(bars.len(), 64);
        assert_eq!(bars.iter().copied().max(), Some(255));
        // The quiet first half is clearly lower than the loud second half.
        assert!(bars[10] < bars[50]);
        assert_eq!(waveform(&[], 8), vec![0; 8]);
        assert_eq!(waveform(&[0.0; 100], 4), vec![0; 4]);
    }

    #[test]
    fn resampling_changes_length() {
        let samples = tone(0.5, 440.0, 0.3);
        let down = resample(&samples, 48_000, 16_000);
        assert!(down.len().abs_diff(samples.len() / 3) <= 1);
        let same = resample(&samples, 48_000, 48_000);
        assert_eq!(same, samples);
    }

    #[test]
    fn opus_round_trip_keeps_length_and_loudness() -> Result<(), CoreError> {
        let samples = tone(1.5, 300.0, 0.4);
        let ogg = encode_ogg(&samples)?;
        assert!(ogg.starts_with(b"OggS"));
        // 1.5 s of speech-quality audio is far smaller than raw PCM.
        assert!(ogg.len() < samples.len());
        let decoded = decode_ogg(&ogg)?;
        assert!(
            decoded.len().abs_diff(samples.len()) <= FRAME,
            "{} vs {}",
            decoded.len(),
            samples.len()
        );
        let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
        let (a, b) = (rms(&samples), rms(&decoded));
        assert!((a - b).abs() < 0.15, "rms {a} vs {b}");
        Ok(())
    }

    #[test]
    fn decoding_garbage_fails() {
        assert!(decode_ogg(b"definitely not ogg").is_err());
    }

    #[test]
    fn speed_change_scales_length_and_keeps_pitch() {
        let samples = tone(2.0, 300.0, 0.4);
        for speed in [1.5_f32, 2.0] {
            let fast = change_speed(&samples, speed);
            let expected = samples.len() as f32 / speed;
            assert!(
                (fast.len() as f32 - expected).abs() < 2.0,
                "{speed}: {}",
                fast.len()
            );
            // Pitch check: count zero crossings per second (300 Hz -> ~600).
            let crossings = fast
                .windows(2)
                .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
                .count() as f32;
            let hz = crossings / (fast.len() as f32 / RATE as f32);
            assert!((hz - 300.0).abs() < 40.0, "speed {speed}: {hz} Hz");
        }
        assert_eq!(change_speed(&samples, 1.0), samples);
    }
}

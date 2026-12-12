//! UI helpers for media messages: the waveform path of voice messages.

/// Bars drawn per voice message; the path uses a 64 x 24 grid.
const BARS: usize = 64;

/// SVG path of a waveform: one vertical line per bar, centered in a 24 unit
/// high box. `levels` (0 to 255 each) are resampled to 64 bars; an empty list
/// gives a flat line of small bars.
pub fn wave_path(levels: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut path = String::with_capacity(BARS * 18);
    for i in 0..BARS {
        let level = if levels.is_empty() {
            40
        } else {
            let from = i * levels.len() / BARS;
            let to = ((i + 1) * levels.len() / BARS)
                .max(from + 1)
                .min(levels.len());
            levels[from.min(to - 1)..to]
                .iter()
                .copied()
                .max()
                .unwrap_or(0)
        };
        let half = 1.5 + f32::from(level) / 255.0 * 10.0;
        let _ = write!(
            path,
            "M {x} {top:.1} L {x} {bottom:.1} ",
            x = f32::from(u8::try_from(i).unwrap_or(63)) + 0.5,
            top = 12.0 - half,
            bottom = 12.0 + half
        );
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_has_one_segment_per_bar() {
        for levels in [vec![], vec![0, 255], (0..200).collect::<Vec<u8>>()] {
            let path = wave_path(&levels);
            assert_eq!(path.matches('M').count(), BARS);
            assert_eq!(path.matches('L').count(), BARS);
        }
    }

    #[test]
    fn loud_bars_are_taller() {
        let quiet = wave_path(&[0; 64]);
        let loud = wave_path(&[255; 64]);
        assert!(quiet.starts_with("M 0.5 10.5 L 0.5 13.5"));
        assert!(loud.starts_with("M 0.5 0.5 L 0.5 23.5"));
    }
}

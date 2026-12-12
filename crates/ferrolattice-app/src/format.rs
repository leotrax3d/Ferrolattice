//! Times and dates for the room list and the timeline (local time zone).

use chrono::{DateTime, Local, NaiveDate, TimeZone as _};

/// Where a day lies relative to today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Day {
    Today,
    Yesterday,
    Other,
}

fn local(ms: u64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(i64::try_from(ms).ok()?).single()
}

/// `14:05`.
pub fn clock(ms: u64) -> String {
    local(ms).map_or_else(String::new, |t| t.format("%H:%M").to_string())
}

/// Classifies the day of `ms` against `today`.
pub fn day_of(ms: u64, today: NaiveDate) -> Day {
    let Some(date) = local(ms).map(|t| t.date_naive()) else {
        return Day::Other;
    };
    if date == today {
        Day::Today
    } else if today.pred_opt() == Some(date) {
        Day::Yesterday
    } else {
        Day::Other
    }
}

pub fn today() -> NaiveDate {
    Local::now().date_naive()
}

/// German systems get `24.12.2026`, all others `2026-12-24`.
pub fn date(ms: u64) -> String {
    let pattern = if prefers_german() {
        "%d.%m.%Y"
    } else {
        "%Y-%m-%d"
    };
    local(ms).map_or_else(String::new, |t| t.format(pattern).to_string())
}

fn prefers_german() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .is_some_and(|v| v.starts_with("de"))
}

/// File size for people: `812 B`, `2.4 MB`. Decimal units, one decimal place
/// from the megabyte up (like file managers on both platforms).
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} B"),
        1 => format!("{value:.0} KB"),
        _ => format!("{value:.1} {}", UNITS[unit]),
    }
}

/// Length of audio or video: `0:07`, `12:30`, `1:02:03`.
pub fn duration(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{}:{seconds:02}", total / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_days() {
        let now = Local::now();
        let ms = |t: DateTime<Local>| u64::try_from(t.timestamp_millis()).unwrap_or(0);
        let today = now.date_naive();
        assert_eq!(day_of(ms(now), today), Day::Today);
        assert_eq!(
            day_of(ms(now - chrono::Duration::days(1)), today),
            Day::Yesterday
        );
        assert_eq!(
            day_of(ms(now - chrono::Duration::days(5)), today),
            Day::Other
        );
    }

    #[test]
    fn sizes_for_people() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_000), "1 KB");
        assert_eq!(size(1_843), "2 KB");
        assert_eq!(size(2_457_600), "2.5 MB");
        assert_eq!(size(48_234_496), "48.2 MB");
        assert_eq!(size(3_000_000_000), "3.0 GB");
    }

    #[test]
    fn durations() {
        assert_eq!(duration(0), "0:00");
        assert_eq!(duration(7_400), "0:07");
        assert_eq!(duration(62_000), "1:02");
        assert_eq!(duration(3_723_000), "1:02:03");
    }

    #[test]
    fn clock_has_five_chars() {
        assert_eq!(clock(1_700_000_000_000).len(), 5);
    }
}

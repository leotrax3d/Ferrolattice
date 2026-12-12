//! The emoji picker's data: a compact table embedded in the binary
//! (`data/emoji.tsv`: group, emoji, English name; ~1,900 entries, 45 KB,
//! derived from the Unicode emoji list, skin-tone variants left out).
//! Parsed once on first use; nothing else is loaded or decoded.

use std::sync::OnceLock;

use crate::EmojiRow;

const DATA: &str = include_str!("../data/emoji.tsv");
/// Emojis per picker row.
pub const PER_ROW: usize = 8;
/// Number of categories (groups in the data).
pub const CATEGORIES: usize = 9;
/// Most results a search shows.
const MAX_RESULTS: usize = 240;

struct Entry {
    group: usize,
    emoji: &'static str,
    name: &'static str,
}

fn entries() -> &'static [Entry] {
    static ENTRIES: OnceLock<Vec<Entry>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        DATA.lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, '\t');
                let group = parts.next()?.parse().ok()?;
                Some(Entry {
                    group,
                    emoji: parts.next()?,
                    name: parts.next()?,
                })
            })
            .collect()
    })
}

/// The emojis of `category`, or, if `query` is not empty, all emojis whose
/// English name contains every word of the query (any category).
pub fn find(query: &str, category: usize) -> Vec<&'static str> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return entries()
            .iter()
            .filter(|e| e.group == category)
            .map(|e| e.emoji)
            .collect();
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    entries()
        .iter()
        .filter(|e| words.iter().all(|w| e.name.contains(w)))
        .map(|e| e.emoji)
        .take(MAX_RESULTS)
        .collect()
}

/// Splits emojis into picker rows of [`PER_ROW`].
pub fn rows(emojis: &[&str]) -> Vec<EmojiRow> {
    emojis
        .chunks(PER_ROW)
        .map(|chunk| {
            let at = |i: usize| chunk.get(i).copied().unwrap_or_default().into();
            EmojiRow {
                e0: at(0),
                e1: at(1),
                e2: at(2),
                e3: at(3),
                e4: at(4),
                e5: at(5),
                e6: at(6),
                e7: at(7),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_is_complete() {
        let all = entries();
        assert!(all.len() > 1500, "{} entries", all.len());
        for group in 0..CATEGORIES {
            assert!(all.iter().any(|e| e.group == group), "group {group} empty");
        }
        assert!(
            all.iter()
                .all(|e| !e.emoji.is_empty() && !e.name.is_empty())
        );
    }

    #[test]
    fn category_and_search() {
        assert!(find("", 0).contains(&"😀"));
        assert!(!find("", 1).contains(&"😀"));
        assert!(find("thumbs up", 0).contains(&"👍"));
        assert!(find("  THUMBS  ", 5).contains(&"👍"));
        assert_eq!(find("zzzzzz", 0).len(), 0);
        assert!(find("face", 0).len() <= MAX_RESULTS);
    }

    #[test]
    fn rows_are_padded() {
        let rows = rows(&["a", "b", "c", "d", "e", "f", "g", "h", "i"]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].e7, "h");
        assert_eq!(rows[1].e0, "i");
        assert_eq!(rows[1].e1, "");
    }
}

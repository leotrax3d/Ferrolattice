//! Color emoji as pictures. Slint's software renderer cannot draw color
//! fonts, so the emojis come from a pack of small Twemoji PNGs (CC-BY 4.0,
//! `data/LICENSE-TWEMOJI`) embedded in the binary. Nothing is decoded until
//! an emoji is on screen, and only a few hundred decoded pictures are kept.
//!
//! Pack layout (written by `tools/pack_emoji.py`): `FLEM`, `u32` count,
//! then per emoji `u16` key length, key (the emoji without U+FE0F), `u32`
//! offset and `u32` length of its PNG; the PNG data follows the index.

use std::{cell::RefCell, collections::HashMap, sync::OnceLock};

use slint::{ComponentHandle as _, Rgba8Pixel, SharedPixelBuffer};

use crate::{EmojiImages, MainWindow};

const PACK: &[u8] = include_bytes!("../data/emoji.pack");
/// Decoded pictures kept at most (40 x 40 x 4 bytes each).
const CACHE_LIMIT: usize = 512;
/// An emoji sequence (flags, families, ...) has at most this many code points.
const LONGEST_SEQUENCE: usize = 12;
/// Messages with at most this many emojis (and nothing else) are shown big.
const MOST_BIG: usize = 5;

struct Pack {
    entries: HashMap<&'static str, (usize, usize)>,
    payload: &'static [u8],
}

fn pack() -> &'static Pack {
    static PACK_INDEX: OnceLock<Pack> = OnceLock::new();
    PACK_INDEX.get_or_init(|| {
        parse(PACK).unwrap_or_else(|| Pack {
            entries: HashMap::new(),
            payload: &[],
        })
    })
}

fn parse(data: &'static [u8]) -> Option<Pack> {
    fn take<const N: usize>(data: &[u8], at: &mut usize) -> Option<[u8; N]> {
        let bytes: [u8; N] = data.get(*at..*at + N)?.try_into().ok()?;
        *at += N;
        Some(bytes)
    }
    if data.get(..4)? != b"FLEM" {
        return None;
    }
    let mut at = 4;
    let count = u32::from_le_bytes(take(data, &mut at)?) as usize;
    let mut entries = HashMap::with_capacity(count);
    let mut raw = Vec::with_capacity(count);
    for _ in 0..count {
        let key_len = usize::from(u16::from_le_bytes(take(data, &mut at)?));
        let key = std::str::from_utf8(data.get(at..at + key_len)?).ok()?;
        at += key_len;
        let offset = u32::from_le_bytes(take(data, &mut at)?) as usize;
        let len = u32::from_le_bytes(take(data, &mut at)?) as usize;
        raw.push((key, offset, len));
    }
    let payload = data.get(at..)?;
    for (key, offset, len) in raw {
        if offset.checked_add(len)? <= payload.len() {
            entries.insert(key, (offset, len));
        }
    }
    Some(Pack { entries, payload })
}

/// The lookup key of an emoji: without the variation selector U+FE0F.
fn key(emoji: &str) -> String {
    emoji.chars().filter(|c| *c != '\u{fe0f}').collect()
}

fn decode(emoji: &str) -> Option<slint::Image> {
    let pack = pack();
    let &(offset, len) = pack.entries.get(key(emoji).as_str())?;
    let png = pack.payload.get(offset..offset + len)?;
    let rgba = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
    );
    Some(slint::Image::from_rgba8(buffer))
}

/// The picture of one emoji (an empty image if there is none).
pub fn image_of(emoji: &str) -> slint::Image {
    thread_local! {
        static CACHE: RefCell<HashMap<String, slint::Image>> = RefCell::new(HashMap::new());
    }
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(found) = cache.get(emoji) {
            return found.clone();
        }
        let image = decode(emoji).unwrap_or_default();
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(emoji.to_owned(), image.clone());
        image
    })
}

/// The emojis of `text` if it consists of nothing but 1 to 5 of them.
pub fn only_emojis(text: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = text.trim().chars().collect();
    let pack = pack();
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let longest = LONGEST_SEQUENCE.min(chars.len() - at);
        let end = (at + 1..=at + longest).rev().find(|&end| {
            let candidate: String = chars[at..end].iter().collect();
            pack.entries.contains_key(key(&candidate).as_str())
        })?;
        found.push(chars[at..end].iter().collect::<String>());
        at = end;
        if found.len() > MOST_BIG {
            return None;
        }
    }
    (!found.is_empty()).then_some(found)
}

pub fn install(window: &MainWindow) {
    let images = window.global::<EmojiImages>();
    images.on_image(|emoji| image_of(&emoji));
    images.on_count(|text| only_emojis(&text).map_or(0, |e| i32::try_from(e.len()).unwrap_or(0)));
    images.on_part(|text, n| {
        only_emojis(&text)
            .and_then(|e| e.into_iter().nth(usize::try_from(n).unwrap_or(0)))
            .map(|e| image_of(&e))
            .unwrap_or_default()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_covers_the_picker_data() {
        let table = include_str!("../data/emoji.tsv");
        let total = table.lines().count();
        let missing = table
            .lines()
            .filter_map(|l| l.split('\t').nth(1))
            .filter(|e| !pack().entries.contains_key(key(e).as_str()))
            .count();
        assert!(
            missing * 50 < total,
            "{missing} of {total} emojis have no picture"
        );
    }

    #[test]
    fn decodes_pictures() {
        for emoji in ["👍", "❤️", "😂", "🏳️‍🌈"] {
            let image = image_of(emoji);
            assert!(image.size().width > 0, "{emoji}");
        }
        assert_eq!(image_of("x").size().width, 0);
    }

    #[test]
    fn recognizes_emoji_only_text() {
        assert_eq!(only_emojis("👍").as_deref(), Some(&["👍".to_owned()][..]));
        assert_eq!(only_emojis(" 😀😀❤️ ").map(|e| e.len()), Some(3));
        assert_eq!(only_emojis("hi 😀"), None);
        assert_eq!(only_emojis("1"), None);
        assert_eq!(only_emojis("😀😀😀😀😀😀"), None);
        assert_eq!(only_emojis(""), None);
        assert_eq!(only_emojis("👨‍👩‍👧").map(|e| e.len()), Some(1));
    }
}

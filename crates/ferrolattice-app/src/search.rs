//! Search in the chat list: case and diacritics do not matter, and every
//! word of the query has to occur in the name.

/// Lower case, without accents ("Zoë" -> "zoe", "Straße" -> "strasse").
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'ç' | 'ć' | 'č' | 'ĉ' | 'ċ' => out.push('c'),
            'ď' | 'đ' => out.push('d'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => out.push('g'),
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
            'ł' | 'ĺ' | 'ľ' | 'ļ' => out.push('l'),
            'ñ' | 'ń' | 'ň' | 'ņ' => out.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
            'ŕ' | 'ř' | 'ŗ' => out.push('r'),
            'ś' | 'ŝ' | 'š' | 'ş' => out.push('s'),
            'ť' | 'ţ' => out.push('t'),
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
            'ý' | 'ÿ' | 'ŷ' => out.push('y'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            // Combining accents left over from decomposed text.
            '\u{300}'..='\u{36f}' => {}
            c => out.push(c),
        }
    }
    out
}

/// The words of a search text, folded.
pub fn words(query: &str) -> Vec<String> {
    fold(query).split_whitespace().map(str::to_owned).collect()
}

/// Does `name` contain every word? No words match everything.
pub fn matches(name: &str, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let name = fold(name);
    words.iter().all(|w| name.contains(w.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_case_and_diacritics() {
        assert!(matches("Müller Straße", &words("muller")));
        assert!(matches("Zoë", &words("ZOE")));
        assert!(matches("Café Crème", &words("cafe creme")));
        assert!(matches("Straße", &words("STRASSE")));
        assert!(matches("Ångström", &words("angstrom")));
    }

    #[test]
    fn words_combine_in_any_order() {
        assert!(matches("Family chat 2024", &words("chat family")));
        assert!(matches("Family chat 2024", &words("  fam   2024 ")));
        assert!(!matches("Family chat", &words("family work")));
    }

    #[test]
    fn empty_query_matches_everything() {
        assert!(matches("anything", &words("")));
        assert!(matches("anything", &words("   ")));
    }
}

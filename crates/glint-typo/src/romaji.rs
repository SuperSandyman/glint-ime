//! Romaji parsing / kana normalization / QWERTY key geometry.
//!
//! Mirrors `npu_lab.conversion.typo.parse_romaji` and `scripts/mem75_typo_core.py`
//! (MEM-78 method B). Legitimate Hepburn/Kunrei spelling variants (`shi`/`si`,
//! `tsu`/`tu`, `fu`/`hu`, sokuon, ん, pending trailing consonants) are accepted
//! and never classified as typos.

use std::sync::OnceLock;

use crate::romaji_table::ROMAJI_TO_KANA;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parse {
    pub reading: String,
    pub valid: bool,
    pub pending: bool,
    pub consumed: usize,
}

fn sorted_tokens() -> &'static Vec<(&'static str, &'static str)> {
    static TOKENS: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    TOKENS.get_or_init(|| {
        let mut sorted: Vec<(&str, &str)> = ROMAJI_TO_KANA.to_vec();
        // Python: sorted(_ROMAJI_TO_KANA, key=lambda item: (-len(item), item))
        sorted.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));
        sorted
    })
}

fn is_consonant(ch: char) -> bool {
    matches!(
        ch,
        'b' | 'c' | 'd' | 'f' | 'g' | 'h' | 'j' | 'k' | 'l' | 'm' | 'n' | 'p' | 'q' | 'r'
            | 's' | 't' | 'v' | 'w' | 'x' | 'y' | 'z'
    )
}

fn vowel_or_y(ch: char) -> bool {
    matches!(ch, 'a' | 'i' | 'u' | 'e' | 'o' | 'y')
}

pub fn parse_romaji(value: &str) -> Parse {
    if value.is_empty() {
        return Parse {
            reading: String::new(),
            valid: false,
            pending: false,
            consumed: 0,
        };
    }
    let chars: Vec<char> = value.chars().collect();
    let tokens = sorted_tokens();
    let mut out = String::with_capacity(value.len());
    let mut index = 0usize;
    let mut pending = false;
    while index < chars.len() {
        let rest = &chars[index..];
        let rest_str: String = rest.iter().collect();
        if rest_str.starts_with("tch") {
            out.push_str("っち");
            index += 3;
            continue;
        }
        if chars[index] == 'n' {
            if rest_str.starts_with("n'") {
                out.push('ん');
                index += 2;
                continue;
            }
            if rest.len() >= 2 && chars[index + 1] == 'n' {
                if rest.len() > 2 && vowel_or_y(chars[index + 2]) {
                    out.push('ん');
                    index += 1;
                } else {
                    out.push('ん');
                    index += 2;
                }
                continue;
            }
            if rest.len() == 1 {
                out.push('ん');
                index += 1;
                pending = true;
                continue;
            }
            if !vowel_or_y(chars[index + 1]) {
                out.push('ん');
                index += 1;
                continue;
            }
        }
        let ch = chars[index];
        if index + 1 < chars.len()
            && chars[index + 1] == ch
            && is_consonant(ch)
            && ch != 'n'
            && ch != 'y'
        {
            out.push('っ');
            index += 1;
            continue;
        }
        let mut matched: Option<(&'static str, &'static str)> = None;
        for (token, kana) in tokens.iter() {
            if rest_str.starts_with(token) {
                matched = Some((token, kana));
                break;
            }
        }
        if let Some((token, kana)) = matched {
            out.push_str(kana);
            index += token.chars().count();
            continue;
        }
        // Incomplete but still a valid prefix of some table token.
        let mut is_prefix = false;
        for (token, _) in tokens.iter() {
            if token.starts_with(&rest_str) {
                is_prefix = true;
                break;
            }
        }
        return Parse {
            reading: out,
            valid: false,
            pending: is_prefix,
            consumed: index,
        };
    }
    Parse {
        reading: out,
        valid: true,
        pending,
        consumed: index,
    }
}

/// Katakana -> hiragana normalization (same mapping as `normalize_reading`).
pub fn normalize_reading(text: &str) -> String {
    text.chars()
        .map(|ch| {
            let code = ch as u32;
            if (0x30A1..=0x30F6).contains(&code) || code == 0x30FD || code == 0x30FE {
                char::from_u32(code - 0x60).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect()
}

/// `log1p(max(0, rank)) / log1p(40000)` (same denominator as MEM-75).
pub fn rank_penalty(rank: i64) -> f64 {
    let clamped = if rank > 0 { rank as f64 } else { 0.0 };
    clamped.ln_1p() / (40000.0f64).ln_1p()
}

#[derive(Clone, Copy, Debug)]
struct KeyCoord {
    x: f64,
    y: f64,
}

const KEY_ORDER: &str = "qwertyuiopasdfghjklzxcvbnm";

fn key_coords() -> &'static Vec<(char, KeyCoord)> {
    static COORDS: OnceLock<Vec<(char, KeyCoord)>> = OnceLock::new();
    COORDS.get_or_init(|| {
        let mut v = Vec::with_capacity(26);
        for (row, y, offset) in [
            ("qwertyuiop", 0.0, 0.0),
            ("asdfghjkl", 1.0, 0.25),
            ("zxcvbnm", 2.0, 0.75),
        ] {
            for (x, key) in row.chars().enumerate() {
                v.push((
                    key,
                    KeyCoord {
                        x: x as f64 + offset,
                        y,
                    },
                ));
            }
        }
        // Sanity: KEY_ORDER is the concatenation in insertion order.
        debug_assert_eq!(
            v.iter().map(|(c, _)| *c).collect::<String>().as_str(),
            KEY_ORDER
        );
        v
    })
}

/// Deterministic QWERTY neighbors in the same order as the Python reference.
pub fn adjacent_keys(ch: char) -> Vec<char> {
    let coords = key_coords();
    let Some(point) = coords.iter().find(|(k, _)| *k == ch).map(|(_, p)| p) else {
        return Vec::new();
    };
    coords
        .iter()
        .filter(|(key, other)| {
            *key != ch
                && (point.x - other.x).abs() <= 1.1
                && (point.y - other.y).abs() <= 1.0
        })
        .map(|(key, _)| *key)
        .collect()
}

pub fn key_distance(first: char, second: char) -> f64 {
    let coords = key_coords();
    let a = coords.iter().find(|(k, _)| *k == first).map(|(_, p)| p);
    let b = coords.iter().find(|(k, _)| *k == second).map(|(_, p)| p);
    match (a, b) {
        (Some(a), Some(b)) => (a.x - b.x).abs() + (a.y - b.y).abs(),
        _ => f64::NAN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_and_sokuon() {
        let parsed = parse_romaji("kakkiwotorimodosu");
        assert!(parsed.valid);
        assert_eq!(parsed.reading, "かっきをとりもどす");
    }

    #[test]
    fn accepts_kunrei_and_hepburn_equally() {
        assert_eq!(parse_romaji("shita").reading, parse_romaji("sita").reading);
        assert_eq!(parse_romaji("tsukau").reading, parse_romaji("tukau").reading);
        assert_eq!(parse_romaji("fuku").reading, parse_romaji("huku").reading);
    }

    #[test]
    fn pending_consonant_is_not_invalid_midway() {
        let parsed = parse_romaji("kak");
        assert!(parsed.pending);
        assert!(!parsed.valid);
        assert_eq!(parsed.reading, "か");
    }

    #[test]
    fn n_handling() {
        assert_eq!(parse_romaji("kanji").reading, "かんじ");
        assert_eq!(parse_romaji("kanna").reading, "かんな");
        assert_eq!(parse_romaji("hon").reading, "ほん");
        assert!(parse_romaji("hon").pending);
    }

    #[test]
    fn non_ascii_is_invalid() {
        assert!(!parse_romaji("あko").valid);
    }

    #[test]
    fn normalize_katakana() {
        assert_eq!(normalize_reading("カタカナ"), "かたかな");
    }

    #[test]
    fn adjacent_keys_match_geometry() {
        let keys = adjacent_keys('a');
        for expected in ['q', 'w', 's', 'z'] {
            assert!(keys.contains(&expected), "missing {expected} in {keys:?}");
        }
        assert!(adjacent_keys('1').is_empty());
    }
}

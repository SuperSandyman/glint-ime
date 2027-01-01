//! Romaji -> kana composer.
//!
//! The parser mirrors the MEM-78 reference `parse_romaji` (legitimate spelling
//! variants such as shi/si, tsu/tu, fu/hu, sokuon and ん are accepted). The
//! composer keeps the raw typed keys intact at all times and exposes the
//! unconsumed pending suffix so incomplete consonants and spelling variants
//! are never destroyed.

use std::sync::OnceLock;

const ROMAJI_TSV: &str = include_str!("../data/romaji-kana.tsv");

fn table() -> &'static Vec<Vec<(&'static str, &'static str)>> {
    static TABLE: OnceLock<Vec<Vec<(&'static str, &'static str)>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut rules: Vec<(&'static str, &'static str)> = Vec::new();
        // Leak the parsed strings once; the table is small and lives for the
        // process lifetime.
        for line in ROMAJI_TSV.lines() {
            if line.is_empty() || line.starts_with("token\t") {
                continue;
            }
            let mut parts = line.splitn(2, '\t');
            let token = parts.next().unwrap_or("");
            let kana = parts.next().unwrap_or("");
            if token.is_empty() || kana.is_empty() {
                continue;
            }
            let token: &'static str = Box::leak(token.to_string().into_boxed_str());
            let kana: &'static str = Box::leak(kana.to_string().into_boxed_str());
            rules.push((token, kana));
        }
        rules.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(b.0)));
        let mut by_first: Vec<Vec<(&'static str, &'static str)>> = vec![Vec::new(); 128];
        for (token, kana) in rules {
            let first = token.as_bytes()[0];
            if (first as usize) < 128 {
                by_first[first as usize].push((token, kana));
            }
        }
        by_first
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parse {
    pub reading: String,
    pub valid: bool,
    pub pending: bool,
    pub consumed: usize,
}

fn is_consonant(byte: u8) -> bool {
    matches!(
        byte,
        b'b' | b'c'
            | b'd'
            | b'f'
            | b'g'
            | b'h'
            | b'j'
            | b'k'
            | b'l'
            | b'm'
            | b'n'
            | b'p'
            | b'q'
            | b'r'
            | b's'
            | b't'
            | b'v'
            | b'w'
            | b'x'
            | b'y'
            | b'z'
    )
}

fn vowel_or_y(byte: u8) -> bool {
    matches!(byte, b'a' | b'i' | b'u' | b'e' | b'o' | b'y')
}

/// Parse lower-case romaji and Japanese punctuation, including explicit n' boundaries.
pub fn parse_romaji(value: &str) -> Parse {
    parse_with_boundaries(value, false, |_, _| {})
}

// Report raw and reading byte offsets before each romaji token.
fn parse_with_boundaries(
    value: &str,
    share_n: bool,
    mut boundary: impl FnMut(usize, usize),
) -> Parse {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return Parse {
            reading: String::new(),
            valid: false,
            pending: false,
            consumed: 0,
        };
    }
    if !bytes.iter().enumerate().all(|(i, &b)| {
        b.is_ascii_lowercase()
            || matches!(b, b'-' | b'!' | b'?' | b',' | b'.')
            || (b == b'\'' && i > 0 && bytes[i - 1] == b'n')
    }) {
        return Parse {
            reading: String::new(),
            valid: false,
            pending: false,
            consumed: 0,
        };
    }
    let table = table();
    let mut out = String::with_capacity(value.len());
    let mut index = 0usize;
    let mut pending = false;
    while index < bytes.len() {
        boundary(index, out.len());
        let rest = &bytes[index..];
        if rest.len() >= 3 && &rest[..3] == b"tch" {
            out.push_str("っち");
            index += 3;
            continue;
        }
        if bytes[index] == b'n' {
            if rest.len() >= 2 && rest[1] == b'\'' {
                out.push('ん');
                index += 2;
                continue;
            }
            if rest.len() >= 2 && rest[1] == b'n' {
                // nn completes ん. Only the alternate reading reuses the second n.
                if share_n && rest.len() > 2 && vowel_or_y(rest[2]) {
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
            if !vowel_or_y(rest[1]) {
                out.push('ん');
                index += 1;
                continue;
            }
        }
        let ch = bytes[index];
        if index + 1 < bytes.len()
            && bytes[index + 1] == ch
            && is_consonant(ch)
            && ch != b'n'
            && ch != b'y'
        {
            out.push('っ');
            index += 1;
            continue;
        }
        let mut matched: Option<(&str, &str)> = None;
        if (ch as usize) < 128 {
            for (token, kana) in table[ch as usize].iter() {
                if rest.starts_with(token.as_bytes()) {
                    matched = Some((token, kana));
                    break;
                }
            }
        }
        if let Some((token, kana)) = matched {
            out.push_str(kana);
            index += token.len();
            continue;
        }
        let mut is_prefix = false;
        if (ch as usize) < 128 {
            for (token, _) in table[ch as usize].iter() {
                if token.as_bytes().starts_with(rest) {
                    is_prefix = true;
                    break;
                }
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

/// Keep spellings such as konnichiha available without changing the preedit.
pub(crate) fn alternate_n_reading(raw: &str, reading: &str) -> Option<String> {
    if !raw.as_bytes().windows(3).any(|w| w.starts_with(b"nn") && vowel_or_y(w[2])) {
        return None;
    }
    let alt = parse_with_boundaries(raw, true, |_, _| {});
    (alt.valid && alt.reading != reading).then_some(alt.reading)
}

/// Katakana -> hiragana normalization.
pub fn normalize_hiragana(text: &str) -> String {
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

pub fn correction_eligible(raw: &str) -> bool {
    (3..=32).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_lowercase())
        && raw.contains(['a', 'i', 'u', 'e', 'o'])
}

/// A kana reading can contain long vowel marks and Japanese punctuation.
pub fn is_kana_reading(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|c| {
            let code = c as u32;
            (0x3041..=0x3096).contains(&code)
                || code == 0x309D
                || code == 0x309E
                || matches!(c, 'ー' | '！' | '？' | '、' | '。')
                || (0x30A1..=0x30F6).contains(&code)
        })
}

#[derive(Clone, Debug, Default)]
pub struct Composer {
    raw: String,
    reading: String,
    pending_suffix: String,
    valid: bool,
    pending: bool,
    literal: bool,
    preedit: String,
}

impl Composer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn reading(&self) -> &str {
        &self.reading
    }

    pub fn effective_reading(&self) -> &str {
        if self.literal {
            &self.raw
        } else {
            &self.reading
        }
    }

    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    pub fn pending_suffix(&self) -> &str {
        &self.pending_suffix
    }

    pub fn is_valid(&self) -> bool {
        self.valid
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn is_literal(&self) -> bool {
        self.literal
    }

    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub fn is_kana(&self) -> bool {
        !self.literal && is_kana_reading(&self.reading)
    }

    pub fn push_char(&mut self, c: char) -> bool {
        if self.raw.len() >= 256 || c.is_control() {
            return false;
        }
        self.raw.push(c);
        self.recompute();
        true
    }

    pub fn push_str(&mut self, text: &str) -> bool {
        let mut changed = false;
        for c in text.chars() {
            if self.push_char(c) {
                changed = true;
            }
        }
        changed
    }

    pub fn pop_char(&mut self) -> bool {
        if self.literal || self.reading.is_empty() || self.pending_suffix.len() > 1 {
            return self.pop_raw();
        }
        // Preserve the spelling of all unaffected tokens. A doubled consonant
        // needs an explicit っ once its following syllable disappears.
        let mut last = (0, 0);
        let mut doubled = 0;
        parse_with_boundaries(&self.raw, false, |raw, kana| {
            if raw == last.0 + 1 && &self.reading[last.1..kana] == "っ" {
                doubled += 1;
            } else {
                doubled = 0;
            }
            last = (raw, kana);
        });
        let mut tail = self.preedit[last.1..].to_owned();
        tail.pop();
        self.raw.truncate(last.0 - doubled);
        if doubled > 0 {
            // xtu -> っ, xxtu -> っっ, etc.
            self.raw.push_str(&"x".repeat(doubled));
            self.raw.push_str("tu");
        }
        // A digraph such as kyo loses only the small kana: きょ -> き.
        if !tail.is_empty() {
            if let Some((token, _)) = table().iter().flatten().find(|(_, kana)| *kana == tail) {
                self.raw.push_str(token);
            }
        }
        self.recompute();
        true
    }

    pub(crate) fn pop_raw(&mut self) -> bool {
        if self.raw.pop().is_none() {
            return false;
        }
        self.recompute();
        true
    }

    pub fn clear(&mut self) {
        self.raw.clear();
        self.recompute();
    }

    fn recompute(&mut self) {
        self.pending_suffix.clear();
        self.pending = false;
        self.valid = false;
        self.literal = false;
        if self.raw.is_empty() {
            self.reading.clear();
            self.preedit.clear();
            return;
        }
        let parsed = parse_romaji(&self.raw);
        // Keep unparseable filenames and identifiers intact instead of
        // converting only their initial syllables (e.g. "abc.txt").
        if !parsed.valid && !parsed.pending && !self.raw.bytes().all(|b| b.is_ascii_lowercase()) {
            self.mark_literal();
            return;
        }
        self.reading = parsed.reading;
        self.valid = parsed.valid;
        self.pending = parsed.pending;
        self.pending_suffix = self.raw[parsed.consumed.min(self.raw.len())..].to_string();
        if self.reading.is_empty() && !self.pending_suffix.is_empty() {
            // Not romaji at all (e.g. "qwerty"): preserve the raw keys.
            self.mark_literal();
            return;
        }
        if self.reading.is_empty() && self.raw.is_empty() {
            self.preedit.clear();
            return;
        }
        if self.reading.is_empty() {
            self.mark_literal();
            return;
        }
        self.preedit = format!("{}{}", self.reading, self.pending_suffix);
    }

    fn mark_literal(&mut self) {
        self.literal = true;
        self.valid = false;
        self.pending = matches!(
            parse_romaji(&self.raw),
            Parse {
                valid: false,
                pending: true,
                ..
            }
        );
        self.reading = self.raw.clone();
        self.pending_suffix.clear();
        self.preedit = self.raw.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composes_basic_and_sokuon() {
        let parsed = parse_romaji("kakkiwotorimodosu");
        assert!(parsed.valid);
        assert_eq!(parsed.reading, "かっきをとりもどす");
        let mut c = Composer::new();
        assert!(c.push_str("kanji"));
        assert_eq!(c.raw(), "kanji");
        assert_eq!(c.reading(), "かんじ");
        assert_eq!(c.preedit(), "かんじ");
        assert!(c.is_kana());
    }

    #[test]
    fn accepts_kunrei_and_hepburn_equally() {
        assert_eq!(parse_romaji("shita").reading, parse_romaji("sita").reading);
        assert_eq!(parse_romaji("tsukau").reading, parse_romaji("tukau").reading);
        assert_eq!(parse_romaji("fuku").reading, parse_romaji("huku").reading);
    }

    #[test]
    fn punctuation_keeps_the_whole_reading_convertible() {
        for (raw, expected) in [
            ("minasankonnnichiha-!", "みなさんこんにちはー！"),
            ("minasannkonnnitiha-!", "みなさんこんにちはー！"),
            ("ko-hi-", "こーひー"),
            ("kyouha,iitenki.", "きょうは、いいてんき。"),
            ("genkidesuka?!", "げんきですか？！"),
            ("sugoi---!!", "すごいーーー！！"),
            ("shin'you", "しんよう"),
            ("!", "！"),
        ] {
            let mut c = Composer::new();
            c.push_str(raw);
            assert_eq!(c.raw(), raw);
            assert_eq!(c.preedit(), expected);
            assert!(c.is_valid() && c.is_kana(), "{raw}");
        }

        let mut c = Composer::new();
        c.push_str("hai,k");
        assert_eq!(c.preedit(), "はい、k");
        c.push_char('a');
        assert_eq!(c.preedit(), "はい、か");
        c.pop_char();
        assert_eq!(c.preedit(), "はい、");
    }

    #[test]
    fn backspace_removes_one_displayed_character() {
        for (raw, steps) in [
            ("konnkaiha", &["こんかい", "こんか", "こん", "こ", ""][..]),
            ("kyou", &["きょ", "き", ""]),
            ("gakkou", &["がっこ", "がっ", "が", ""]),
            ("kakkyu", &["かっき", "かっ", "か", ""]),
            ("kakkka", &["かっっ", "かっ", "か", ""]),
            ("kakk", &["かっ", "か", ""]),
            ("kan'", &["か", ""]),
            ("shink", &["しん", "し", ""]),
            ("ka!", &["か", ""]),
        ] {
            let mut c = Composer::new();
            c.push_str(raw);
            for expected in steps {
                assert!(c.pop_char());
                assert_eq!(c.preedit(), *expected, "{raw}");
            }
            assert!(!c.pop_char());
        }
        let mut c = Composer::new();
        c.push_str("https://ka");
        c.pop_char();
        assert_eq!(c.preedit(), "https://k");
    }

    #[test]
    fn pending_consonant_preserved() {
        let mut c = Composer::new();
        c.push_str("kak");
        assert_eq!(c.raw(), "kak");
        assert_eq!(c.reading(), "か");
        assert_eq!(c.pending_suffix(), "k");
        assert_eq!(c.preedit(), "かk");
        assert!(c.is_pending());
        // Backspace returns to a valid prefix without losing raw data.
        assert!(c.pop_char());
        assert_eq!(c.raw(), "ka");
        assert_eq!(c.preedit(), "か");
        assert!(c.is_valid());
        // Add k again, then o: pending consonant resolves to kyo.
        c.push_char('k');
        c.push_char('o');
        assert_eq!(c.raw(), "kako");
        assert_eq!(c.reading(), "かこ");
    }

    #[test]
    fn pending_y_preserved() {
        let mut c = Composer::new();
        c.push_str("ky");
        assert_eq!(c.raw(), "ky");
        assert_eq!(c.preedit(), "ky");
        c.push_char('o');
        assert_eq!(c.preedit(), "きょ");
    }

    #[test]
    fn n_handling() {
        assert_eq!(parse_romaji("kanji").reading, "かんじ");
        for (raw, expected) in [
            ("suironnennjinn", "すいろんえんじん"),
            ("suiron'enjin", "すいろんえんじん"),
            ("nnanninnunnenno", "んあんいんうんえんお"),
            ("shinnyou", "しんよう"),
            ("kannna", "かんな"),
            ("kan'na", "かんな"),
            ("konnnichiha", "こんにちは"),
        ] {
            assert_eq!(parse_romaji(raw).reading, expected, "{raw}");
        }
        let mut c = Composer::new();
        c.push_str("suironne");
        assert!(c.pop_char());
        assert_eq!(c.raw(), "suironn");
        assert_eq!(c.preedit(), "すいろん");
        c.push_char('e');
        assert_eq!(c.preedit(), "すいろんえ");
        assert_eq!(parse_romaji("hon").reading, "ほん");
        assert!(parse_romaji("hon").pending);
    }

    #[test]
    fn ascii_url_and_non_romaji_preserved() {
        let mut c = Composer::new();
        c.push_str("https://example.invalid/abc");
        assert!(c.is_literal());
        assert_eq!(c.raw(), "https://example.invalid/abc");
        assert_eq!(c.preedit(), c.raw());
        assert_eq!(c.effective_reading(), c.raw());

        for text in ["abc.txt", "foo_bar", "a@example.com", "ver1.2", "a'b"] {
            c.clear();
            c.push_str(text);
            assert!(c.is_literal(), "{text}");
            assert_eq!(c.preedit(), text);
        }

        let mut q = Composer::new();
        q.push_str("qwerty");
        assert_eq!(q.preedit(), "qwerty");
        assert_eq!(q.reading(), "qwerty");
        assert!(q.is_literal());
    }

    #[test]
    fn non_ascii_is_literal() {
        let mut c = Composer::new();
        c.push_char('゙');
        assert_eq!(c.preedit(), "゙");
        assert!(!c.is_kana());
    }
}

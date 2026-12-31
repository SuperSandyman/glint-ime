//! Text normalization for common dictionary entries.
//!
//! - All text is UTF-8 (enforced by parsers before normalization).
//! - Readings and surfaces are normalized with Unicode NFKC (which includes NFC).
//! - Readings additionally use kana normalization: katakana letters are folded to
//!   hiragana so that `カキ` and `かき` address the same reading bucket.
//! - Surfaces are NOT folded to hiragana: surface is the output spelling and must
//!   preserve katakana, kanji, Latin case, etc.

use unicode_normalization::UnicodeNormalization;

/// NFKC-normalize arbitrary dictionary text (used for surface and metadata).
pub fn normalize_nfkc(text: &str) -> String {
    text.nfkc().collect()
}

/// Fold katakana letters (U+30A1..=U+30F6) to hiragana (U+3041..=U+3096),
/// and the katakana iteration marks U+30FD/U+30FE to U+309D/U+309E.
/// Leaves everything else (including U+30FC long vowel mark, `ー`) untouched.
pub fn fold_katakana_to_hiragana(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let folded = match ch {
            '\u{30A1}'..='\u{30F6}' => {
                char::from_u32(ch as u32 - 0x60).unwrap_or(ch)
            }
            '\u{30FD}' => '\u{309D}',
            '\u{30FE}' => '\u{309E}',
            other => other,
        };
        out.push(folded);
    }
    out
}

/// Normalize a dictionary reading: NFKC, then katakana -> hiragana.
pub fn normalize_reading(reading: &str) -> String {
    fold_katakana_to_hiragana(&normalize_nfkc(reading))
}

/// Normalize a surface form: NFKC only (do not fold katakana).
pub fn normalize_surface(surface: &str) -> String {
    normalize_nfkc(surface)
}

/// Validate a single TSV field: no control characters (including NUL, TAB, CR, LF).
pub fn validate_field(label: &str, value: &str) -> std::result::Result<(), String> {
    if value.chars().any(|c| c.is_control()) {
        return Err(format!("{label} contains a control character"));
    }
    Ok(())
}

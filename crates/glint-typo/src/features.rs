//! The frozen 52-feature schema for MEM-78 method B.
//!
//! Order and definitions match `model-config.json` ->
//! `B.featureNames` and `scripts/mem76_core.extract_candidate_features`.

use crate::dictionary::Dictionary;
use crate::romaji::{adjacent_keys, key_distance};
use crate::search::{b_rank_score, CandidateRecord, Prepared, RankingParams};

pub const FEATURE_NAMES: [&str; 52] = [
    "input_len",
    "input_len_log",
    "candidate_romaji_len",
    "candidate_len_delta",
    "original_exact_coverage",
    "original_reading_valid",
    "original_reading_len",
    "original_segment_count",
    "original_unknown_chars",
    "original_unknown_ratio",
    "candidate_segment_count",
    "candidate_unknown_chars",
    "candidate_extra_tokens",
    "candidate_content_change",
    "candidate_edit_cost",
    "candidate_rank_penalty",
    "candidate_dictionary_log_rank",
    "candidate_rank_position",
    "candidate_count_topk",
    "candidate_count_total_log",
    "b_rank_score",
    "b_score_advantage",
    "b_score_gap_to_best",
    "b_score_gap_to_next",
    "edit_kind_deletion",
    "edit_kind_insertion",
    "edit_kind_substitution",
    "edit_kind_transposition",
    "edit_kind_other",
    "edit_pos_abs",
    "edit_pos_frac",
    "edit_span_len",
    "edit_len_delta",
    "is_duplicate_extra",
    "key_distance",
    "is_adjacent_key",
    "changed_token_len",
    "candidate_word_len",
    "bg_score_orig",
    "bg_score_cand",
    "bg_score_diff",
    "bg_unknown_ratio_orig",
    "bg_unknown_ratio_cand",
    "bg_unknown_ratio_diff",
    "tg_score_orig",
    "tg_score_cand",
    "tg_score_diff",
    "tg_unknown_ratio_orig",
    "tg_unknown_ratio_cand",
    "tg_unknown_ratio_diff",
    "candidate_reading_len",
    "reading_len_diff",
];

#[derive(Clone, Debug)]
pub struct EditInfo {
    pub kind: String,
    pub pos: usize,
    pub span_len: usize,
    pub len_delta: i64,
    pub duplicate_extra: i64,
    pub key_distance: f64,
    pub adjacent_key: f64,
    pub changed_chars: usize,
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// Mirrors `scripts/mem76_core.derive_edit`.
pub fn derive_edit(original: &str, candidate: &str) -> EditInfo {
    let a: Vec<char> = original.chars().collect();
    let b: Vec<char> = candidate.chars().collect();
    let len_a = a.len();
    let len_b = b.len();
    if original == candidate {
        return EditInfo {
            kind: "other".to_string(),
            pos: 0,
            span_len: 0,
            len_delta: 0,
            duplicate_extra: 0,
            key_distance: f64::NAN,
            adjacent_key: f64::NAN,
            changed_chars: 0,
        };
    }
    let limit = len_a.min(len_b);
    let mut prefix = 0usize;
    while prefix < limit && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < limit.saturating_sub(prefix)
        && a[len_a - 1 - suffix] == b[len_b - 1 - suffix]
    {
        suffix += 1;
    }
    let a_mid: Vec<char> = a[prefix..len_a - suffix].to_vec();
    let b_mid: Vec<char> = b[prefix..len_b - suffix].to_vec();
    let mut info = EditInfo {
        kind: "other".to_string(),
        pos: prefix,
        span_len: a_mid.len().max(b_mid.len()),
        len_delta: len_b as i64 - len_a as i64,
        duplicate_extra: 0,
        key_distance: f64::NAN,
        adjacent_key: f64::NAN,
        changed_chars: a_mid.len().max(b_mid.len()),
    };
    if len_b + 1 == len_a && a_mid.len() == 1 && b_mid.is_empty() {
        info.kind = "deletion".to_string();
        let ch = a_mid[0];
        let left = if prefix > 0 { Some(a[prefix - 1]) } else { None };
        let right = if prefix + 1 < len_a {
            Some(a[prefix + 1])
        } else {
            None
        };
        if Some(ch) == left || Some(ch) == right {
            info.duplicate_extra = 1;
        }
    } else if len_b == len_a + 1 && a_mid.is_empty() && b_mid.len() == 1 {
        info.kind = "insertion".to_string();
        let ch = b_mid[0];
        let left = if prefix > 0 { Some(a[prefix - 1]) } else { None };
        let right = if prefix < len_a { Some(a[prefix]) } else { None };
        if Some(ch) == left || Some(ch) == right {
            info.duplicate_extra = 1;
        }
    } else if len_a == len_b && a_mid.len() == 1 && b_mid.len() == 1 {
        info.kind = "substitution".to_string();
        let dist = key_distance(a_mid[0], b_mid[0]);
        info.key_distance = dist;
        info.adjacent_key = if adjacent_keys(a_mid[0]).contains(&b_mid[0]) {
            1.0
        } else {
            0.0
        };
    } else if len_a == len_b
        && a_mid.len() == 2
        && b_mid.len() == 2
        && a_mid[0] == b_mid[1]
        && a_mid[1] == b_mid[0]
        && a_mid[0] != a_mid[1]
    {
        info.kind = "transposition".to_string();
        info.key_distance = key_distance(a_mid[0], a_mid[1]);
        info.adjacent_key = if adjacent_keys(a_mid[0]).contains(&a_mid[1]) {
            1.0
        } else {
            0.0
        };
    }
    info
}

/// Extract the 52 features for `candidate` at 1-based `position` in top-k.
pub fn extract_candidate_features(
    input_text: &str,
    prepared: &Prepared,
    candidate: &CandidateRecord,
    dict: &Dictionary,
    params: &RankingParams,
    position: usize,
) -> Vec<f64> {
    let top = &prepared.top_corrections;
    let original = &prepared.original;
    let original_unknown: usize = prepared
        .segments
        .iter()
        .filter(|seg| !seg.is_dictionary)
        .map(|seg| char_len(&seg.text))
        .sum();
    let original_len = char_len(input_text);
    let original_reading = prepared.original_reading.as_deref();
    let candidate_romaji = candidate.romaji.as_str();
    let edit = derive_edit(input_text, candidate_romaji);
    let top_scores: Vec<f64> = top.iter().map(|c| b_rank_score(c, params)).collect();
    let candidate_score = b_rank_score(candidate, params);
    let orig_score = b_rank_score(original, params);
    let best_score = top_scores
        .iter()
        .copied()
        .fold(None::<f64>, |acc, v| match acc {
            None => Some(v),
            Some(a) => Some(if v < a { v } else { a }),
        })
        .unwrap_or(f64::NAN);
    // `sorted(top, key=b_rank_score)` is stable over the already ordered top list.
    let next_score = if position < top.len() {
        top_scores.get(position).copied().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    };
    let (bg_orig, bg_unknown_orig) = dict.gram_features(input_text, 2);
    let (bg_cand, bg_unknown_cand) = dict.gram_features(candidate_romaji, 2);
    let (tg_orig, tg_unknown_orig) = dict.gram_features(input_text, 3);
    let (tg_cand, tg_unknown_cand) = dict.gram_features(candidate_romaji, 3);
    let candidate_reading = candidate.reading.as_deref().unwrap_or("");
    let orig_reading_len = match original_reading {
        Some(r) => char_len(r) as f64,
        None => f64::NAN,
    };
    let reading_len_diff = match original_reading {
        Some(r) => char_len(candidate_reading) as f64 - char_len(r) as f64,
        None => f64::NAN,
    };
    let kind = edit.kind.as_str();
    let features = vec![
        original_len as f64,
        (original_len as f64).ln_1p(),
        char_len(candidate_romaji) as f64,
        char_len(candidate_romaji) as f64 - original_len as f64,
        if prepared.exact_coverage { 1.0 } else { 0.0 },
        if original_reading.is_some() { 1.0 } else { 0.0 },
        orig_reading_len,
        prepared.segments.len() as f64,
        original_unknown as f64,
        if original_len > 0 {
            original_unknown as f64 / original_len as f64
        } else {
            0.0
        },
        candidate.segment_count as f64,
        candidate.unknown_chars as f64,
        candidate.extra_tokens as f64,
        if candidate.content_change { 1.0 } else { 0.0 },
        candidate.edit_cost,
        candidate.rank_penalty,
        (candidate.dictionary_rank.unwrap_or(0) as f64).ln_1p(),
        position as f64,
        top.len() as f64,
        (prepared.total_candidate_count as f64).ln_1p(),
        candidate_score,
        orig_score - candidate_score,
        if !best_score.is_nan() {
            candidate_score - best_score
        } else {
            f64::NAN
        },
        if !next_score.is_nan() {
            next_score - candidate_score
        } else {
            f64::NAN
        },
        if kind == "deletion" { 1.0 } else { 0.0 },
        if kind == "insertion" { 1.0 } else { 0.0 },
        if kind == "substitution" { 1.0 } else { 0.0 },
        if kind == "transposition" { 1.0 } else { 0.0 },
        if kind == "other" { 1.0 } else { 0.0 },
        edit.pos as f64,
        if original_len > 0 {
            edit.pos as f64 / original_len as f64
        } else {
            0.0
        },
        edit.span_len as f64,
        edit.len_delta as f64,
        edit.duplicate_extra as f64,
        edit.key_distance,
        edit.adjacent_key,
        char_len(&candidate.changed_token) as f64,
        char_len(&candidate.candidate_word) as f64,
        bg_orig,
        bg_cand,
        bg_cand - bg_orig,
        bg_unknown_orig,
        bg_unknown_cand,
        bg_unknown_cand - bg_unknown_orig,
        tg_orig,
        tg_cand,
        tg_cand - tg_orig,
        tg_unknown_orig,
        tg_unknown_cand,
        tg_unknown_cand - tg_unknown_orig,
        char_len(candidate_reading) as f64,
        reading_len_diff,
    ];
    debug_assert_eq!(features.len(), FEATURE_NAMES.len());
    features
}

/// Frozen pipeline feeds `np.float32` feature matrices to LightGBM; round each
/// computed feature to binary32 then promote back to f64 before tree traversal.
pub fn round_features_to_f32(features: &[f64]) -> Vec<f64> {
    features
        .iter()
        .map(|&v| {
            if v.is_nan() {
                f64::NAN
            } else {
                (v as f32) as f64
            }
        })
        .collect()
}

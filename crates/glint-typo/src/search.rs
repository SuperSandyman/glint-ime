//! MEM-75/MEM-78-B candidate generation ported to Rust.
//!
//! Pipeline (matches `scripts/mem75_typo_core.py` + `scripts/mem76_core.prepare_b`
//! used by the frozen Python method-B reference):
//! 1. deterministic DP segmentation with dictionary trie/hash lookups,
//! 2. per-segment weighted one-edit inverse search
//!    (adjacent substitution 0.7, transposition 0.8, insertion/deletion 1.0,
//!    duplicate insertion/deletion 0.5) — legitimate romaji spellings are parsed,
//!    never treated as typos,
//! 3. whole-string boundary-crossing repair for multi-token inputs,
//! 4. B-ranking by dictionary rank penalty/edit cost/segment count/unknown chars,
//!    top-k (default 3) candidates; original reading retained as OOV/original path.

use std::collections::{HashMap, HashSet};

use crate::dictionary::Dictionary;
use crate::romaji::{adjacent_keys, normalize_reading, parse_romaji, rank_penalty};

pub const SUBSTITUTION_COST: f64 = 0.7;
pub const TRANSPOSITION_COST: f64 = 0.8;
pub const INSERTION_DELETION_COST: f64 = 1.0;

const PARTICLE_ROMAJI: &[&str] = &[
    "wo", "o", "ha", "ga", "ni", "de", "to", "mo", "no", "he", "ya", "ka", "ne", "yo", "wa",
    "e", "n", "te", "da", "desu",
];
const PARTICLE_HIRA_CHARS: &str = "をおはがにでともへやかねよわえんてだ";
const PARTICLE_HIRA_EXTRA: &str = "です";

#[derive(Clone, Debug, PartialEq)]
pub struct RankingParams {
    pub cost_weight: f64,
    pub freq_weight: f64,
    pub segment_weight: f64,
    pub unknown_weight: f64,
    pub particle_weight: f64,
}

impl Default for RankingParams {
    fn default() -> Self {
        // MEM-75 frozen bRanking.
        RankingParams {
            cost_weight: 5.0,
            freq_weight: 2.0,
            segment_weight: 3.0,
            unknown_weight: 1.0,
            particle_weight: 1.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchConfig {
    pub duplicate_insertion_cost: f64,
    pub top_k: usize,
    pub include_whole_string: Option<bool>,
    pub ranking: RankingParams,
}

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig {
            duplicate_insertion_cost: 0.5,
            top_k: 3,
            include_whole_string: None,
            ranking: RankingParams::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub text: String,
    pub is_dictionary: bool,
    pub rank: Option<i64>,
    pub surface: String,
    pub hira: String,
}

#[derive(Clone, Debug)]
pub struct CandidateRecord {
    pub is_original: bool,
    pub reading: Option<String>,
    pub romaji: String,
    pub edit_cost: f64,
    pub edit_kind: String,
    pub dictionary_rank: Option<i64>,
    pub rank_penalty: f64,
    pub segment_count: i64,
    pub unknown_chars: i64,
    pub extra_tokens: i64,
    pub content_change: bool,
    pub changed_token: String,
    pub candidate_word: String,
    pub dictionary_surface: String,
    pub dictionary_hira: String,
    pub candidate_source: String,
    pub crosses_boundary: bool,
}

#[derive(Clone, Debug)]
pub struct Prepared {
    pub input: String,
    pub segments: Vec<Segment>,
    pub exact_coverage: bool,
    pub original_reading: Option<String>,
    pub corrections: Vec<CandidateRecord>,
    pub top_corrections: Vec<CandidateRecord>,
    pub total_candidate_count: usize,
    pub original: CandidateRecord,
}

fn chars_of(text: &str) -> Vec<char> {
    text.chars().collect()
}

fn string_of(chars: &[char]) -> String {
    chars.iter().collect()
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

fn is_particle_span(segment: &Segment) -> bool {
    if !segment.is_dictionary {
        return false;
    }
    if PARTICLE_ROMAJI.contains(&segment.text.as_str()) {
        return true;
    }
    // Exact set membership, mirroring Python `PARTICLE_HIRA`:
    // single-char particles or the whole token "です". Substring matching
    // (`contains`) would wrongly catch e.g. す/で inside "です" and multi-char
    // readings like えん/へや/はが inside the concatenated char list.
    let hira = segment.hira.as_str();
    (hira.chars().count() == 1 && PARTICLE_HIRA_CHARS.contains(hira))
        || hira == PARTICLE_HIRA_EXTRA
}

pub fn segment_romaji(text: &str, dict: &Dictionary, max_word_length: usize) -> Vec<Segment> {
    let chars = chars_of(text);
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }
    let inf = f64::INFINITY;
    let mut dp = vec![inf; n + 1];
    let mut count = vec![usize::MAX; n + 1];
    let mut prev: Vec<Option<(usize, bool)>> = vec![None; n + 1];
    dp[0] = 0.0;
    count[0] = 0;
    let max_len_global = max_word_length.min(n);
    for start in 0..n {
        if dp[start] == inf {
            continue;
        }
        let cost = dp[start] + 10.0;
        let tokens = count[start] + 1;
        if cost < dp[start + 1] || (cost == dp[start + 1] && tokens < count[start + 1]) {
            dp[start + 1] = cost;
            count[start + 1] = tokens;
            prev[start + 1] = Some((start, false));
        }
        let max_len = max_word_length.min(n - start).min(max_len_global.max(1));
        // Python: range(start+1, min(n, start+max_len)+1)
        let upper = (start + max_len).min(n);
        for end in (start + 1)..=upper {
            let piece = string_of(&chars[start..end]);
            let Some(item) = dict.get(&piece) else {
                continue;
            };
            let penalty = 0.25 + rank_penalty(item.rank) * 0.001;
            let cost = dp[start] + penalty;
            let tokens = count[start] + 1;
            if cost < dp[end] || (cost == dp[end] && tokens < count[end]) {
                dp[end] = cost;
                count[end] = tokens;
                prev[end] = Some((start, true));
            }
        }
    }
    if prev[n].is_none() {
        return vec![Segment {
            text: text.to_string(),
            is_dictionary: false,
            rank: None,
            surface: String::new(),
            hira: String::new(),
        }];
    }
    let mut raw: Vec<Segment> = Vec::new();
    let mut cursor = n;
    while cursor > 0 {
        let (start, is_word) = prev[cursor].expect("prev set");
        let piece = string_of(&chars[start..cursor]);
        if is_word {
            let item = dict.get(&piece).expect("dictionary entry");
            raw.push(Segment {
                text: piece,
                is_dictionary: true,
                rank: Some(item.rank),
                surface: item.surface.clone(),
                hira: item.hira.clone(),
            });
        } else {
            raw.push(Segment {
                text: piece,
                is_dictionary: false,
                rank: None,
                surface: String::new(),
                hira: String::new(),
            });
        }
        cursor = start;
    }
    raw.reverse();
    // Merge contiguous unknown characters (same order as Python reference).
    let mut merged: Vec<Segment> = Vec::new();
    let mut unknown_buffer = String::new();
    for segment in raw {
        if segment.is_dictionary {
            if !unknown_buffer.is_empty() {
                merged.push(Segment {
                    text: std::mem::take(&mut unknown_buffer),
                    is_dictionary: false,
                    rank: None,
                    surface: String::new(),
                    hira: String::new(),
                });
            }
            merged.push(segment);
        } else {
            unknown_buffer.push_str(&segment.text);
        }
    }
    if !unknown_buffer.is_empty() {
        merged.push(Segment {
            text: unknown_buffer,
            is_dictionary: false,
            rank: None,
            surface: String::new(),
            hira: String::new(),
        });
    }
    merged
}

fn token_reading(segment: &Segment) -> Option<String> {
    if segment.is_dictionary && !segment.hira.is_empty() {
        return Some(normalize_reading(&segment.hira));
    }
    let parsed = parse_romaji(&segment.text);
    if !parsed.valid || parsed.reading.is_empty() {
        return None;
    }
    Some(normalize_reading(&parsed.reading))
}

fn segments_reading(segments: &[Segment]) -> Option<String> {
    let mut out = String::new();
    for segment in segments {
        let reading = token_reading(segment)?;
        out.push_str(&reading);
    }
    Some(out)
}

fn reading_for(text: &str, segments: &[Segment]) -> Option<String> {
    let parsed = parse_romaji(text);
    if parsed.valid && !parsed.reading.is_empty() {
        return Some(normalize_reading(&parsed.reading));
    }
    segments_reading(segments)
}

#[derive(Clone, Debug)]
struct InverseCorrection {
    romaji: String,
    rank: i64,
    cost: f64,
    edit_kind: String,
    surface: String,
    hira: String,
}

fn try_add(
    variant: String,
    original: &str,
    result: &mut Vec<InverseCorrection>,
    index: &mut HashMap<String, usize>,
    dict: &Dictionary,
    cost: f64,
    edit_kind: &str,
) {
    if variant.is_empty() || variant == original {
        return;
    }
    // Membership check through the dictionary trie (prefix index).
    if !dict.contains_word(&variant) {
        return;
    }
    let item = dict.get(&variant).expect("trie/hash consistent");
    if let Some(&pos) = index.get(&variant) {
        let current = &result[pos];
        if cost < current.cost || (cost == current.cost && item.rank < current.rank) {
            let cand = InverseCorrection {
                romaji: variant.clone(),
                rank: item.rank,
                cost,
                edit_kind: edit_kind.to_string(),
                surface: item.surface.clone(),
                hira: item.hira.clone(),
            };
            result[pos] = cand;
        }
        return;
    }
    index.insert(variant.clone(), result.len());
    result.push(InverseCorrection {
        romaji: variant,
        rank: item.rank,
        cost,
        edit_kind: edit_kind.to_string(),
        surface: item.surface.clone(),
        hira: item.hira.clone(),
    });
}

fn inverse_corrections(
    text: &str,
    dict: &Dictionary,
    duplicate_insertion_cost: f64,
) -> Vec<InverseCorrection> {
    let all_ascii_lower = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase());
    if !all_ascii_lower {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let chars = chars_of(text);
    let n = chars.len();
    // Deletions from input.
    for i in 0..n {
        let mut variant_chars = chars.clone();
        let removed = variant_chars.remove(i);
        let variant = string_of(&variant_chars);
        let left = if i > 0 { Some(chars[i - 1]) } else { None };
        let right = if i + 1 < n { Some(chars[i + 1]) } else { None };
        let cost = if Some(removed) == left || Some(removed) == right {
            duplicate_insertion_cost
        } else {
            INSERTION_DELETION_COST
        };
        try_add(
            variant,
            text,
            &mut result,
            &mut index,
            dict,
            cost,
            "deletion",
        );
    }
    // Insertions into input.
    for i in 0..=n {
        let left = if i > 0 { Some(chars[i - 1]) } else { None };
        let right = if i < n { Some(chars[i]) } else { None };
        for ch in b'a'..=b'z' {
            let c = ch as char;
            let mut variant_chars = chars.clone();
            variant_chars.insert(i, c);
            let variant = string_of(&variant_chars);
            let cost = if Some(c) == left || Some(c) == right {
                duplicate_insertion_cost
            } else {
                INSERTION_DELETION_COST
            };
            try_add(
                variant,
                text,
                &mut result,
                &mut index,
                dict,
                cost,
                "insertion",
            );
        }
    }
    // Adjacent-key substitutions.
    for (i, &ch) in chars.iter().enumerate() {
        for replacement in adjacent_keys(ch) {
            if replacement == ch {
                continue;
            }
            let mut variant_chars = chars.clone();
            variant_chars[i] = replacement;
            let variant = string_of(&variant_chars);
            try_add(
                variant,
                text,
                &mut result,
                &mut index,
                dict,
                SUBSTITUTION_COST,
                "substitution",
            );
        }
    }
    // Adjacent transpositions.
    for i in 0..n.saturating_sub(1) {
        if chars[i] == chars[i + 1] {
            continue;
        }
        let mut variant_chars = chars.clone();
        variant_chars.swap(i, i + 1);
        let variant = string_of(&variant_chars);
        try_add(
            variant,
            text,
            &mut result,
            &mut index,
            dict,
            TRANSPOSITION_COST,
            "transposition",
        );
    }
    result
}

fn original_segment_spans(segments: &[Segment]) -> Vec<(&Segment, usize, usize)> {
    let mut spans = Vec::with_capacity(segments.len());
    let mut cursor = 0usize;
    for segment in segments {
        let end = cursor + char_len(&segment.text);
        spans.push((segment, cursor, end));
        cursor = end;
    }
    spans
}

fn changed_original_segment<'a>(
    spans: &[(&'a Segment, usize, usize)],
    positions: &[usize],
) -> Option<&'a Segment> {
    let mut covering: Vec<&Segment> = Vec::new();
    for &(segment, start, end) in spans {
        if positions.iter().any(|&pos| start <= pos && pos < end) {
            covering.push(segment);
        }
    }
    if covering.is_empty() {
        if spans.is_empty() || positions.is_empty() {
            return None;
        }
        let pos = positions[0];
        for &(segment, start, end) in spans {
            let mapped = pos.min(end.saturating_sub(1)).max(0);
            if start <= mapped && mapped < end {
                covering.push(segment);
            }
        }
        if covering.is_empty() {
            covering.push(spans[0].0);
        }
    }
    let content: Vec<&Segment> = covering
        .iter()
        .copied()
        .filter(|seg| !is_particle_span(seg))
        .collect();
    let dict_content: Vec<&Segment> = content
        .iter()
        .copied()
        .filter(|seg| seg.is_dictionary)
        .collect();
    if !dict_content.is_empty() {
        Some(dict_content[0])
    } else if !content.is_empty() {
        Some(content[0])
    } else {
        Some(covering[0])
    }
}

fn crosses_segment_boundary(
    spans: &[(&Segment, usize, usize)],
    kind: &str,
    start: usize,
    end: usize,
) -> bool {
    if spans.len() <= 1 {
        return false;
    }
    let boundaries: Vec<usize> = spans[..spans.len() - 1]
        .iter()
        .map(|(_, _, span_end)| *span_end)
        .collect();
    if boundaries.is_empty() {
        return false;
    }
    if kind == "insertion" {
        boundaries.contains(&start)
    } else {
        boundaries.iter().any(|&b| start < b && b < end)
    }
}

struct CorrectionMap {
    records: Vec<CandidateRecord>,
    index: HashMap<String, usize>,
}

impl CorrectionMap {
    fn new() -> Self {
        CorrectionMap {
            records: Vec::new(),
            index: HashMap::new(),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        reading: String,
        romaji: String,
        cost: f64,
        edit_kind: &str,
        rank: i64,
        surface: String,
        hira: String,
        changed_token: String,
        candidate_word: String,
        original_reading: Option<&str>,
        extra_tokens: i64,
        content_change: bool,
        segment_count: i64,
        unknown_chars: i64,
        candidate_source: &str,
        crosses_boundary: bool,
    ) {
        if reading.is_empty() || original_reading == Some(reading.as_str()) {
            return;
        }
        let record = CandidateRecord {
            is_original: false,
            reading: Some(reading.clone()),
            romaji,
            edit_cost: cost,
            edit_kind: edit_kind.to_string(),
            dictionary_rank: Some(rank),
            rank_penalty: 0.0,
            segment_count,
            unknown_chars,
            extra_tokens,
            content_change,
            changed_token,
            candidate_word,
            dictionary_surface: surface,
            dictionary_hira: hira,
            candidate_source: candidate_source.to_string(),
            crosses_boundary,
        };
        if let Some(&pos) = self.index.get(&reading) {
            let existing = &self.records[pos];
            let existing_key = (
                existing.edit_cost,
                existing.segment_count,
                existing.unknown_chars,
                existing.extra_tokens,
                existing.dictionary_rank.unwrap_or(i64::MAX),
            );
            let new_key = (cost, segment_count, unknown_chars, extra_tokens, rank);
            let better = new_key.0 < existing_key.0
                || (new_key.0 == existing_key.0 && new_key.1 < existing_key.1)
                || (new_key.0 == existing_key.0
                    && new_key.1 == existing_key.1
                    && new_key.2 < existing_key.2)
                || (new_key.0 == existing_key.0
                    && new_key.1 == existing_key.1
                    && new_key.2 == existing_key.2
                    && new_key.3 < existing_key.3)
                || (new_key.0 == existing_key.0
                    && new_key.1 == existing_key.1
                    && new_key.2 == existing_key.2
                    && new_key.3 == existing_key.3
                    && new_key.4 < existing_key.4);
            if better {
                self.records[pos] = record;
            }
        } else {
            self.index.insert(reading, self.records.len());
            self.records.push(record);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn whole_string_corrections(
    text: &str,
    dict: &Dictionary,
    segments: &[Segment],
    original_reading: Option<&str>,
    corrections: &mut CorrectionMap,
    duplicate_insertion_cost: f64,
) {
    let all_ascii_lower = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase());
    if !all_ascii_lower {
        return;
    }
    let original_chars = chars_of(text);
    let n = original_chars.len();
    if n == 0 {
        return;
    }
    let original_spans = original_segment_spans(segments);
    let mut seen_variants: HashSet<String> = HashSet::new();
    // (variant, cost, kind, changed_start, changed_end, changed_label)
    let mut variants: Vec<(String, f64, &'static str, usize, usize, String)> = Vec::new();
    for i in 0..n {
        let left = if i > 0 { Some(original_chars[i - 1]) } else { None };
        let right = if i + 1 < n {
            Some(original_chars[i + 1])
        } else {
            None
        };
        let ch = original_chars[i];
        let cost = if Some(ch) == left || Some(ch) == right {
            duplicate_insertion_cost
        } else {
            INSERTION_DELETION_COST
        };
        let variant = string_of(&original_chars[..i])
            + &string_of(&original_chars[i + 1..]);
        variants.push((
            variant,
            cost,
            "deletion",
            i,
            i + 1,
            ch.to_string(),
        ));
    }
    for i in 0..=n {
        let left = if i > 0 { Some(original_chars[i - 1]) } else { None };
        let right = if i < n { Some(original_chars[i]) } else { None };
        for ch_byte in b'a'..=b'z' {
            let c = ch_byte as char;
            let cost = if Some(c) == left || Some(c) == right {
                duplicate_insertion_cost
            } else {
                INSERTION_DELETION_COST
            };
            let variant = string_of(&original_chars[..i])
                + &c.to_string()
                + &string_of(&original_chars[i..]);
            variants.push((variant, cost, "insertion", i, i, c.to_string()));
        }
    }
    for (i, &ch) in original_chars.iter().enumerate() {
        for replacement in adjacent_keys(ch) {
            if replacement == ch {
                continue;
            }
            let mut vchars = original_chars.clone();
            vchars[i] = replacement;
            let variant = string_of(&vchars);
            variants.push((
                variant,
                SUBSTITUTION_COST,
                "substitution",
                i,
                i + 1,
                format!("{ch}>{replacement}"),
            ));
        }
    }
    for i in 0..n.saturating_sub(1) {
        if original_chars[i] == original_chars[i + 1] {
            continue;
        }
        let mut vchars = original_chars.clone();
        vchars.swap(i, i + 1);
        let variant = string_of(&vchars);
        let label: String = original_chars[i..i + 2].iter().collect();
        variants.push((variant, TRANSPOSITION_COST, "transposition", i, i + 2, label));
    }

    for (variant, cost, kind, changed_start, changed_end, changed_label) in variants {
        if variant.is_empty() || variant == text || !seen_variants.insert(variant.clone()) {
            continue;
        }
        let variant_segments = segment_romaji(&variant, dict, 32);
        let Some(reading) = reading_for(&variant, &variant_segments) else {
            continue;
        };
        if original_reading == Some(reading.as_str()) {
            continue;
        }
        let mut spans: Vec<(&Segment, usize, usize)> = Vec::new();
        let mut cursor = 0usize;
        for segment in &variant_segments {
            let start = cursor;
            let end = cursor + char_len(&segment.text);
            spans.push((segment, start, end));
            cursor = end;
        }
        let changed_len = char_len(&variant);
        let mut mentioned: Vec<&Segment> = Vec::new();
        if kind == "insertion" {
            if changed_start >= changed_len {
                continue;
            }
            for &(segment, start, end) in &spans {
                if segment.is_dictionary && start <= changed_start && changed_start < end {
                    mentioned.push(segment);
                }
            }
        } else if kind == "deletion" {
            let gap = changed_start;
            for &(segment, start, end) in &spans {
                if !segment.is_dictionary {
                    continue;
                }
                if (start < gap && gap < end)
                    || (gap == 0 && start == 0)
                    || (gap == changed_len && end == changed_len && start < end)
                {
                    mentioned.push(segment);
                }
            }
        } else {
            let end_pos = changed_end.min(changed_len);
            let mut covered_positions: Vec<usize> = if changed_start < end_pos {
                (changed_start..end_pos).collect()
            } else {
                Vec::new()
            };
            if covered_positions.is_empty() {
                covered_positions.push(changed_start.min(changed_len.saturating_sub(1)));
            }
            let mut ok = true;
            for pos in covered_positions {
                let mut covering = Vec::new();
                for &(segment, start, end) in &spans {
                    if segment.is_dictionary && start <= pos && pos < end {
                        covering.push(segment);
                    }
                }
                if covering.is_empty() {
                    ok = false;
                    break;
                }
                mentioned.extend(covering);
            }
            if !ok {
                continue;
            }
        }
        if mentioned.is_empty() {
            continue;
        }
        let content: Vec<&Segment> = mentioned
            .iter()
            .copied()
            .filter(|seg| !is_particle_span(seg))
            .collect();
        let (best, content_change) = if content.is_empty() {
            let best = mentioned
                .iter()
                .copied()
                .min_by_key(|seg| seg.rank.unwrap_or(1_000_000_000))
                .expect("mentioned non-empty");
            (best, false)
        } else {
            let best = content
                .iter()
                .copied()
                .min_by_key(|seg| seg.rank.unwrap_or(1_000_000_000))
                .expect("content non-empty");
            (best, true)
        };
        // Python `min` keeps the first item on rank ties; min_by_key also returns
        // the first minimum for our slice order.
        let best_rank = best.rank.unwrap_or(1_000_000_000);
        let extra_tokens = (variant_segments.len() as i64 - segments.len() as i64).max(0);
        let segment_count = variant_segments.len() as i64;
        let unknown_chars = variant_segments
            .iter()
            .filter(|seg| !seg.is_dictionary)
            .map(|seg| char_len(&seg.text) as i64)
            .sum::<i64>();
        let original_positions: Vec<usize> = if kind == "deletion" {
            vec![changed_start]
        } else if kind == "insertion" {
            let mut anchor = if changed_start > 0 {
                changed_start - 1
            } else {
                0
            };
            if anchor >= n && n > 0 {
                anchor = n - 1;
            }
            vec![anchor]
        } else {
            let end_pos = changed_end.min(n);
            let positions: Vec<usize> = if changed_start < end_pos {
                (changed_start..end_pos).collect()
            } else {
                Vec::new()
            };
            if positions.is_empty() {
                vec![changed_start.min(n.saturating_sub(1))]
            } else {
                positions
            }
        };
        let original_segment = changed_original_segment(&original_spans, &original_positions);
        let changed_token = match original_segment {
            Some(seg) => seg.text.clone(),
            None => changed_label,
        };
        let crosses = crosses_segment_boundary(&original_spans, kind, changed_start, changed_end);
        let candidate_source = if crosses {
            "boundary_crossing"
        } else {
            "whole_string_local"
        };
        corrections.record(
            reading,
            variant,
            cost,
            kind,
            best_rank,
            best.surface.clone(),
            best.hira.clone(),
            changed_token,
            best.text.clone(),
            original_reading,
            extra_tokens,
            content_change,
            segment_count,
            unknown_chars,
            candidate_source,
            crosses,
        );
    }
}

pub fn b_rank_score(record: &CandidateRecord, params: &RankingParams) -> f64 {
    params.cost_weight * record.edit_cost
        + params.freq_weight * record.rank_penalty
        + params.segment_weight * record.segment_count as f64
        + params.unknown_weight * record.unknown_chars as f64
        + params.particle_weight * if record.content_change { 0.0 } else { 1.0 }
}

fn compare_candidate_order(a: &CandidateRecord, b: &CandidateRecord, params: &RankingParams) -> std::cmp::Ordering {
    let sa = b_rank_score(a, params);
    let sb = b_rank_score(b, params);
    sa.partial_cmp(&sb)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| {
            a.dictionary_rank
                .unwrap_or(i64::MAX)
                .cmp(&b.dictionary_rank.unwrap_or(i64::MAX))
        })
        .then_with(|| {
            a.reading
                .as_deref()
                .unwrap_or("")
                .cmp(b.reading.as_deref().unwrap_or(""))
        })
}

/// Generate MEM-75 B-mode candidates for one input.
pub fn prepare_b(
    text: &str,
    dict: &Dictionary,
    original_override: Option<&str>,
    config: &SearchConfig,
) -> Prepared {
    let segments = segment_romaji(text, dict, 32);
    let derived_original = reading_for(text, &segments);
    let original_reading = match original_override {
        Some(v) => Some(v.to_string()),
        None => derived_original,
    };
    let include_whole_string = match config.include_whole_string {
        Some(flag) => flag,
        None => segments.len() > 1,
    };
    let exact_coverage = !segments.is_empty() && segments.iter().all(|s| s.is_dictionary);
    let mut corrections_map = CorrectionMap::new();
    // Prefixes as in Python.
    let mut prefixes: Vec<String> = Vec::with_capacity(segments.len());
    let mut running = String::new();
    for segment in &segments {
        prefixes.push(running.clone());
        running.push_str(&segment.text);
    }
    for (index, segment) in segments.iter().enumerate() {
        if is_particle_span(segment) {
            continue;
        }
        let prefix = &prefixes[index];
        let suffix = &running[prefix.len() + segment.text.len()..];
        let source = &segment.text;
        for correction in inverse_corrections(source, dict, config.duplicate_insertion_cost) {
            let new_text = format!("{prefix}{}{suffix}", correction.romaji);
            let variant_segments = segment_romaji(&new_text, dict, 32);
            let Some(reading) = reading_for(&new_text, &variant_segments) else {
                continue;
            };
            let unknown_chars = variant_segments
                .iter()
                .filter(|seg| !seg.is_dictionary)
                .map(|seg| char_len(&seg.text) as i64)
                .sum::<i64>();
            corrections_map.record(
                reading,
                new_text,
                correction.cost,
                &correction.edit_kind,
                correction.rank,
                correction.surface,
                correction.hira,
                source.clone(),
                correction.romaji,
                original_reading.as_deref(),
                0,
                true,
                variant_segments.len() as i64,
                unknown_chars,
                "segment",
                false,
            );
        }
    }
    if include_whole_string {
        whole_string_corrections(
            text,
            dict,
            &segments,
            original_reading.as_deref(),
            &mut corrections_map,
            config.duplicate_insertion_cost,
        );
    }
    let mut corrections = corrections_map.records;
    for record in &mut corrections {
        if let Some(rank) = record.dictionary_rank {
            record.rank_penalty = rank_penalty(rank);
        }
    }
    corrections.sort_by(|a, b| compare_candidate_order(a, b, &config.ranking));
    let top_corrections: Vec<CandidateRecord> = corrections
        .iter()
        .take(config.top_k)
        .cloned()
        .collect();
    let original = CandidateRecord {
        is_original: true,
        reading: original_reading.clone(),
        romaji: text.to_string(),
        edit_cost: 0.0,
        edit_kind: String::new(),
        dictionary_rank: None,
        rank_penalty: 0.0,
        segment_count: segments.len() as i64,
        unknown_chars: 0,
        extra_tokens: 0,
        content_change: true,
        changed_token: String::new(),
        candidate_word: String::new(),
        dictionary_surface: String::new(),
        dictionary_hira: String::new(),
        candidate_source: "original".to_string(),
        crosses_boundary: false,
    };
    Prepared {
        input: text.to_string(),
        segments,
        exact_coverage,
        original_reading,
        total_candidate_count: corrections.len(),
        corrections,
        top_corrections,
        original,
    }
}

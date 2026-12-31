//! Common dictionary entry model, strict TSV parser/writer and deduplication.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::{DictError, Result};
use crate::normalize::{normalize_nfkc, normalize_reading, normalize_surface};
use crate::validate::{validate_metadata, validate_segment, validate_version};

/// Resource limits applied to every imported/loaded file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_line_bytes: usize,
}

impl Limits {
    pub const DEFAULT_MAX_ENTRIES: usize = 2_000_000;
    pub const DEFAULT_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
    pub const DEFAULT_MAX_LINE_BYTES: usize = 64 * 1024;
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: Self::DEFAULT_MAX_ENTRIES,
            max_file_bytes: Self::DEFAULT_MAX_FILE_BYTES,
            max_line_bytes: Self::DEFAULT_MAX_LINE_BYTES,
        }
    }
}

/// A common dictionary entry. `cost` is a Mozc-style dictionary cost: smaller
/// values are preferred. It is NOT a model score; see `axes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub reading: String,
    pub surface: String,
    pub pos: String,
    pub cost: i32,
    pub freq: Option<u64>,
    pub source: String,
    pub license: String,
    pub pack_id: String,
    pub pack_version: String,
}

impl Entry {
    /// Deduplication key mandated by the contract.
    pub fn dedupe_key(&self) -> (String, String, String, String) {
        (
            self.reading.clone(),
            self.surface.clone(),
            self.pos.clone(),
            self.source.clone(),
        )
    }

    /// Normalize fields in place: NFKC everywhere, kana normalization on reading.
    pub fn normalize(&mut self) -> Result<()> {
        self.reading = normalize_reading(&self.reading);
        self.surface = normalize_surface(&self.surface);
        self.pos = normalize_nfkc(&self.pos);
        self.source = normalize_nfkc(&self.source);
        self.license = normalize_nfkc(&self.license);
        self.pack_id = normalize_nfkc(&self.pack_id);
        self.pack_version = normalize_nfkc(&self.pack_version);
        self.validate()
    }

    /// Validate fields (no control chars, non-empty required values, safe ids).
    pub fn validate(&self) -> Result<()> {
        if self.reading.is_empty() {
            return Err(DictError::schema("reading must not be empty"));
        }
        if self.reading.chars().any(|c| c.is_whitespace()) {
            return Err(DictError::schema(format!(
                "reading must not contain whitespace: {:?}",
                self.reading
            )));
        }
        if self.surface.is_empty() {
            return Err(DictError::schema("surface must not be empty"));
        }
        for (label, value) in [
            ("reading", &self.reading),
            ("surface", &self.surface),
            ("pos", &self.pos),
            ("source", &self.source),
            ("license", &self.license),
            ("pack_id", &self.pack_id),
            ("pack_version", &self.pack_version),
        ] {
            if value.chars().any(|c| c.is_control()) {
                return Err(DictError::schema(format!(
                    "{label} contains a control character"
                )));
            }
        }
        validate_metadata("pos", &self.pos)?;
        validate_metadata("source", &self.source)?;
        validate_metadata("license", &self.license)?;
        validate_metadata("pack_id", &self.pack_id)?;
        validate_metadata("pack_version", &self.pack_version)?;
        validate_segment("pack_id", &self.pack_id)?;
        validate_version(&self.pack_version)?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct ParsedTsv {
    pub entries: Vec<Entry>,
    pub raw_count: usize,
    pub duplicates: usize,
}

const HEADER_WITH_FREQ: &str =
    "reading\tsurface\tpos\tcost\tfreq\tsource\tlicense\tpack_id\tpack_version";
const HEADER_WITHOUT_FREQ: &str =
    "reading\tsurface\tpos\tcost\tsource\tlicense\tpack_id\tpack_version";
const OUTPUT_HEADER: &str = HEADER_WITH_FREQ;

/// Parse the common UTF-8 TSV format. The header is required and strict.
/// Duplicate keys `(reading, surface, pos, source)` are collapsed, keeping the
/// lowest cost (then the highest freq).
pub fn parse_common_tsv(bytes: &[u8], limits: Limits) -> Result<ParsedTsv> {
    if bytes.len() as u64 > limits.max_file_bytes {
        return Err(DictError::limit(format!(
            "file is {} bytes, limit is {}",
            bytes.len(),
            limits.max_file_bytes
        )));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| DictError::Utf8(format!("TSV is not valid UTF-8: {e}")))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| DictError::schema("empty TSV: missing header"))?;
    if header.len() > limits.max_line_bytes {
        return Err(DictError::limit("header line is too long"));
    }
    let has_freq = if header == HEADER_WITH_FREQ {
        true
    } else if header == HEADER_WITHOUT_FREQ {
        false
    } else {
        return Err(DictError::schema(format!(
            "unsupported TSV header: {header:?}"
        )));
    };
    let expected_columns = if has_freq { 9 } else { 8 };

    let mut raw = Vec::new();
    let mut raw_count = 0usize;
    for (idx, line) in lines.enumerate() {
        let line_no = idx + 2;
        if line.len() > limits.max_line_bytes {
            return Err(DictError::limit(format!(
                "line {line_no} is {} bytes, limit is {}",
                line.len(),
                limits.max_line_bytes
            )));
        }
        if line.is_empty() {
            return Err(DictError::schema(format!("line {line_no}: blank line")));
        }
        raw_count += 1;
        if raw_count > limits.max_entries {
            return Err(DictError::limit(format!(
                "row count {raw_count} exceeds max_entries {}",
                limits.max_entries
            )));
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != expected_columns {
            return Err(DictError::schema(format!(
                "line {line_no}: expected {expected_columns} columns, got {}",
                cols.len()
            )));
        }
        let (freq_idx, source_idx) = if has_freq {
            (Some(4), 5)
        } else {
            (None, 4)
        };
        let cost_str = cols[3];
        let cost: i32 = cost_str.parse().map_err(|_| {
            DictError::schema(format!(
                "line {line_no}: invalid cost {:?}",
                cost_str
            ))
        })?;
        let freq = match freq_idx {
            Some(i) if !cols[i].is_empty() => Some(cols[i].parse::<u64>().map_err(|_| {
                DictError::schema(format!(
                    "line {line_no}: invalid freq {:?}",
                    cols[i]
                ))
            })?),
            _ => None,
        };
        let mut entry = Entry {
            reading: cols[0].to_string(),
            surface: cols[1].to_string(),
            pos: cols[2].to_string(),
            cost,
            freq,
            source: cols[source_idx].to_string(),
            license: cols[source_idx + 1].to_string(),
            pack_id: cols[source_idx + 2].to_string(),
            pack_version: cols[source_idx + 3].to_string(),
        };
        entry
            .normalize()
            .map_err(|e| DictError::schema(format!("line {line_no}: {e}")))?;
        raw.push(entry);
    }
    if raw.is_empty() {
        return Err(DictError::schema("TSV contains no entries"));
    }
    let raw_count_before = raw.len();
    let (entries, duplicates) = deduplicate(raw);
    Ok(ParsedTsv {
        entries,
        raw_count: raw_count_before,
        duplicates,
    })
}

/// Collapse duplicate keys. Lower `cost` wins; on equal cost higher `freq` wins;
/// otherwise the first occurrence is kept. Returns (entries, duplicate_count).
pub fn deduplicate(entries: Vec<Entry>) -> (Vec<Entry>, usize) {
    let mut index: HashMap<(String, String, String, String), usize> = HashMap::new();
    let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
    let mut duplicates = 0usize;
    for entry in entries {
        let key = entry.dedupe_key();
        if let Some(&pos) = index.get(&key) {
            duplicates += 1;
            let existing = &mut out[pos];
            let replace = entry.cost < existing.cost
                || (entry.cost == existing.cost
                    && entry.freq.unwrap_or(0) > existing.freq.unwrap_or(0));
            if replace {
                *existing = entry;
            }
        } else {
            index.insert(key, out.len());
            out.push(entry);
        }
    }
    (out, duplicates)
}

/// Sort entries into a deterministic canonical order.
pub fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        (
            &a.reading,
            &a.surface,
            &a.pos,
            &a.source,
            &a.pack_id,
            &a.pack_version,
            a.cost,
            a.freq,
        )
            .cmp(&(
                &b.reading,
                &b.surface,
                &b.pos,
                &b.source,
                &b.pack_id,
                &b.pack_version,
                b.cost,
                b.freq,
            ))
    });
}

/// Serialize entries to canonical common TSV (UTF-8, 9 columns including freq).
pub fn write_common_tsv(entries: &[Entry]) -> Result<Vec<u8>> {
    let mut out = String::new();
    out.push_str(OUTPUT_HEADER);
    out.push('\n');
    for entry in entries {
        entry.validate()?;
        out.push_str(&entry.reading);
        out.push('\t');
        out.push_str(&entry.surface);
        out.push('\t');
        out.push_str(&entry.pos);
        out.push('\t');
        out.push_str(&entry.cost.to_string());
        out.push('\t');
        if let Some(freq) = entry.freq {
            out.push_str(&freq.to_string());
        }
        out.push('\t');
        out.push_str(&entry.source);
        out.push('\t');
        out.push_str(&entry.license);
        out.push('\t');
        out.push_str(&entry.pack_id);
        out.push('\t');
        out.push_str(&entry.pack_version);
        out.push('\n');
    }
    Ok(out.into_bytes())
}

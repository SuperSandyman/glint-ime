//! Minimal local-only history store for the W1 vertical slice.
//!
//! Full asynchronous/pack behavior is owned by W5 (`glint-history`); this W1
//! implementation provides the safe foundation required by the core: local
//! JSONL file, capacity limit, learning OFF switch, sensitive-input stop,
//! atomic temp+fsync+rename saves and corrupt-file recovery.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub reading: String,
    pub surface: String,
    pub timestamp_secs: u64,
}

#[derive(Clone, Debug)]
pub struct History {
    path: Option<PathBuf>,
    enabled: bool,
    max_entries: usize,
    entries: Vec<HistoryEntry>,
    half_life_days: f64,
    corrupt_backup: Option<PathBuf>,
}

impl History {
    pub fn in_memory(enabled: bool, max_entries: usize) -> Self {
        Self {
            path: None,
            enabled,
            max_entries: max_entries.max(1),
            entries: Vec::new(),
            half_life_days: 30.0,
            corrupt_backup: None,
        }
    }

    pub fn load(
        path: Option<PathBuf>,
        enabled: bool,
        max_entries: usize,
    ) -> Self {
        let mut history = Self::in_memory(enabled, max_entries);
        history.path = path;
        history.load_from_disk();
        history
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn corrupt_backup_path(&self) -> Option<&Path> {
        self.corrupt_backup.as_deref()
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn set_max_entries(&mut self, max_entries: usize) {
        self.max_entries = max_entries.max(1);
        self.trim();
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn set_half_life_days(&mut self, days: f64) {
        if days > 0.0 && days.is_finite() {
            self.half_life_days = days;
        }
    }

    fn load_from_disk(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        if !path.exists() {
            return;
        }
        let parsed = fs::read_to_string(path)
            .ok()
            .and_then(|text| parse_jsonl(&text));
        match parsed {
            Some(mut entries) => {
                entries.sort_by_key(|e| e.timestamp_secs);
                self.entries = entries;
                self.trim();
            }
            None => {
                // Corrupt file: move aside and start from an empty history.
                let backup = corrupt_name(path);
                let _ = fs::rename(path, &backup);
                self.corrupt_backup = Some(backup);
                self.entries.clear();
            }
        }
    }

    fn trim(&mut self) {
        if self.entries.len() > self.max_entries {
            let excess = self.entries.len() - self.max_entries;
            self.entries.drain(0..excess);
        }
    }

    /// Record an explicit commit. Sensitive input and disabled learning are
    /// skipped entirely. Returns true if the entry was recorded.
    pub fn record(
        &mut self,
        reading: &str,
        surface: &str,
        timestamp_secs: u64,
        sensitive: bool,
    ) -> bool {
        if sensitive || !self.enabled || reading.is_empty() || surface.is_empty() {
            return false;
        }
        self.entries.push(HistoryEntry {
            reading: reading.to_string(),
            surface: surface.to_string(),
            timestamp_secs,
        });
        self.trim();
        let _ = self.save();
        true
    }

    /// Frequency × recency score; returns 0 when disabled or sensitive.
    pub fn score(
        &self,
        reading: &str,
        surface: &str,
        now_secs: u64,
        sensitive: bool,
    ) -> f64 {
        if sensitive || !self.enabled {
            return 0.0;
        }
        let half_life_secs = self.half_life_days * 86_400.0;
        let mut total = 0.0;
        for entry in &self.entries {
            if entry.reading == reading && entry.surface == surface {
                let age = now_secs.saturating_sub(entry.timestamp_secs) as f64;
                let decay = if half_life_secs > 0.0 {
                    0.5_f64.powf(age / half_life_secs)
                } else {
                    1.0
                };
                total += decay;
            }
        }
        total
    }

    pub fn reset(&mut self) {
        self.entries.clear();
        let _ = self.save();
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut content = String::new();
        for entry in &self.entries {
            content.push_str(&format!(
                "{{\"reading\":\"{}\",\"surface\":\"{}\",\"timestamp\":{}}}\n",
                escape(&entry.reading),
                escape(&entry.surface),
                entry.timestamp_secs
            ));
        }
        let tmp = path.with_file_name(format!(
            "{}.tmp.{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("history.jsonl"),
            std::process::id()
        ));
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        if let Some(parent) = path.parent() {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    }

    pub fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn unescape(value: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn parse_jsonl(text: &str) -> Option<Vec<HistoryEntry>> {
    let mut entries = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let rest = line.trim();
        if !(rest.starts_with('{') && rest.ends_with('}')) {
            return None;
        }
        let body = &rest[1..rest.len() - 1];
        let mut reading: Option<String> = None;
        let mut surface: Option<String> = None;
        let mut timestamp: Option<u64> = None;
        for part in split_json_fields(body) {
            let (key, raw) = part.split_once(':')?;
            let key = key.trim();
            let raw = raw.trim();
            match key {
                "\"reading\"" => {
                    if !(raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2) {
                        return None;
                    }
                    reading = Some(unescape(&raw[1..raw.len() - 1])?);
                }
                "\"surface\"" => {
                    if !(raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2) {
                        return None;
                    }
                    surface = Some(unescape(&raw[1..raw.len() - 1])?);
                }
                "\"timestamp\"" => {
                    timestamp = Some(raw.parse::<u64>().ok()?);
                }
                _ => return None,
            }
        }
        entries.push(HistoryEntry {
            reading: reading?,
            surface: surface?,
            timestamp_secs: timestamp?,
        });
    }
    Some(entries)
}

fn split_json_fields(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_string && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            continue;
        }
        if ch == ',' && !in_string {
            out.push(&body[start..idx]);
            start = idx + 1;
        }
    }
    if start < body.len() {
        out.push(&body[start..]);
    }
    out
}

fn corrupt_name(path: &Path) -> PathBuf {
    let base = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("history.jsonl");
    let mut candidate = path.with_file_name(format!("{base}.corrupt"));
    let mut n = 1u32;
    while candidate.exists() {
        candidate = path.with_file_name(format!("{base}.corrupt.{n}"));
        n += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "glint-history-test-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn records_scores_and_caps_entries() {
        let dir = temp_dir("basic");
        let path = dir.join("history.jsonl");
        let mut h = History::load(Some(path.clone()), true, 2);
        assert!(h.record("きょう", "今日", 100, false));
        assert!(h.record("かんじ", "漢字", 101, false));
        assert!(h.record("へんかん", "変換", 102, false));
        assert_eq!(h.entries().len(), 2);
        assert!(h.score("きょう", "今日", 200, false) == 0.0);
        assert!(h.score("へんかん", "変換", 102, false) > 0.0);
        // Reload from disk preserves entries.
        let reloaded = History::load(Some(path), true, 2);
        assert_eq!(reloaded.entries().len(), 2);
        assert_eq!(reloaded.entries()[1].surface, "変換");
    }

    #[test]
    fn disabled_and_sensitive_skip_record_and_read() {
        let mut h = History::in_memory(false, 10);
        assert!(!h.record("きょう", "今日", 10, false));
        assert_eq!(h.score("きょう", "今日", 10, false), 0.0);
        h.set_enabled(true);
        assert!(!h.record("ひみつ", "秘密", 10, true));
        assert!(h.entries().is_empty());
        assert_eq!(h.score("ひみつ", "秘密", 10, true), 0.0);
    }

    #[test]
    fn corrupt_file_is_quarantined_and_reset() {
        let dir = temp_dir("corrupt");
        let path = dir.join("history.jsonl");
        fs::write(&path, "{not valid json}\n").unwrap();
        let mut h = History::load(Some(path.clone()), true, 10);
        assert!(h.entries().is_empty());
        let backup = h.corrupt_backup_path().expect("backup").to_path_buf();
        assert!(backup.exists());
        assert!(!path.exists());
        assert!(h.record("きょう", "今日", 5, false));
        assert!(path.exists());
    }

    #[test]
    fn reset_clears_and_saves() {
        let dir = temp_dir("reset");
        let path = dir.join("history.jsonl");
        let mut h = History::load(Some(path.clone()), true, 10);
        h.record("きょう", "今日", 1, false);
        h.reset();
        assert!(h.entries().is_empty());
        let reloaded = History::load(Some(path), true, 10);
        assert!(reloaded.entries().is_empty());
    }
}

//! Persistent storage helpers: deterministic JSONL encoding, atomic writes,
//! advisory process locks and corrupt-file quarantine.

use crate::types::{
    io_err, HistoryEntry, HistoryError, HISTORY_FILE_NAME, HISTORY_LOCK_FILE_NAME,
    HISTORY_SCHEMA_VERSION, MAX_FIELD_CHARS,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedEntry {
    v: u32,
    reading: String,
    surface: String,
    count: u64,
    correction_count: u64,
    first_ms: u64,
    last_ms: u64,
    last_correction_ms: Option<u64>,
}

/// Key used for the in-memory index.
pub(crate) type EntryKey = (String, String);

/// Serialize entries deterministically (BTreeMap order, one JSON object per line).
pub(crate) fn serialize_entries(
    entries: &BTreeMap<EntryKey, HistoryEntry>,
) -> Result<Vec<u8>, HistoryError> {
    let mut out = Vec::new();
    for entry in entries.values() {
        let record = PersistedEntry {
            v: HISTORY_SCHEMA_VERSION,
            reading: entry.reading.clone(),
            surface: entry.surface.clone(),
            count: entry.count,
            correction_count: entry.correction_count,
            first_ms: entry.first_ms,
            last_ms: entry.last_ms,
            last_correction_ms: entry.last_correction_ms,
        };
        let line = serde_json::to_string(&record)
            .map_err(|e| HistoryError::Serialization(e.to_string()))?;
        out.extend_from_slice(line.as_bytes());
        out.push(b'\n');
    }
    Ok(out)
}

/// Parse a JSONL history file. Any malformed line or schema mismatch makes the
/// whole file corrupt so the caller can quarantine it and initialize safely.
pub(crate) fn parse_entries(bytes: &[u8]) -> Result<BTreeMap<EntryKey, HistoryEntry>, String> {
    if bytes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let text = std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8: {e}"))?;
    let mut entries: BTreeMap<EntryKey, HistoryEntry> = BTreeMap::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        // v0.1.1 stored one row per commit, with Unix seconds.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Legacy { reading: String, surface: String, timestamp: u64 }
        let rec: PersistedEntry = serde_json::from_str(line).or_else(|_| {
            serde_json::from_str::<Legacy>(line).map(|old| {
                let ms = old.timestamp.saturating_mul(1000);
                PersistedEntry {
                    v: HISTORY_SCHEMA_VERSION, reading: old.reading, surface: old.surface,
                    count: 1, correction_count: 0, first_ms: ms, last_ms: ms,
                    last_correction_ms: None,
                }
            })
        })
            .map_err(|e| format!("line {line_no}: invalid JSON record: {e}"))?;
        if rec.v != HISTORY_SCHEMA_VERSION {
            return Err(format!(
                "line {line_no}: unsupported schema version {} (expected {})",
                rec.v, HISTORY_SCHEMA_VERSION
            ));
        }
        validate_persisted(&rec).map_err(|msg| format!("line {line_no}: {msg}"))?;
        let key = (rec.reading.clone(), rec.surface.clone());
        let incoming = HistoryEntry {
            reading: rec.reading,
            surface: rec.surface,
            count: rec.count,
            correction_count: rec.correction_count,
            first_ms: rec.first_ms,
            last_ms: rec.last_ms,
            last_correction_ms: rec.last_correction_ms,
        };
        entries
            .entry(key)
            .and_modify(|existing| {
                existing.count = existing.count.saturating_add(incoming.count);
                existing.correction_count = existing
                    .correction_count
                    .saturating_add(incoming.correction_count);
                existing.first_ms = existing.first_ms.min(incoming.first_ms);
                existing.last_ms = existing.last_ms.max(incoming.last_ms);
                existing.last_correction_ms = match (
                    existing.last_correction_ms,
                    incoming.last_correction_ms,
                ) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
            })
            .or_insert(incoming);
    }
    Ok(entries)
}

fn validate_persisted(rec: &PersistedEntry) -> Result<(), String> {
    if rec.reading.is_empty() || rec.reading.chars().count() > MAX_FIELD_CHARS {
        return Err("invalid reading length".to_string());
    }
    if rec.surface.is_empty() || rec.surface.chars().count() > MAX_FIELD_CHARS {
        return Err("invalid surface length".to_string());
    }
    if rec.reading.contains('\0') || rec.surface.contains('\0') {
        return Err("field contains NUL".to_string());
    }
    if rec.count == 0 {
        return Err("count must be > 0".to_string());
    }
    if rec.correction_count > rec.count {
        return Err("correction_count exceeds count".to_string());
    }
    if rec.last_ms < rec.first_ms {
        return Err("last_ms precedes first_ms".to_string());
    }
    if let Some(last_corr) = rec.last_correction_ms {
        if rec.correction_count == 0 {
            return Err("last_correction_ms present without correction_count".to_string());
        }
        if last_corr < rec.first_ms || last_corr > rec.last_ms {
            return Err("last_correction_ms out of range".to_string());
        }
    } else if rec.correction_count > 0 {
        return Err("correction_count present without last_correction_ms".to_string());
    }
    Ok(())
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically write `bytes` to `path`: temp file in the same directory,
/// `write_all`, `fsync`, optional hook, `rename`, then directory `fsync`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), HistoryError> {
    atomic_write_with(path, bytes, |_| {})
}

fn atomic_write_with<F: FnOnce(&Path)>(path: &Path, bytes: &[u8], before_rename: F) -> Result<(), HistoryError> {
    let dir = path.parent().ok_or_else(|| {
        HistoryError::InvalidConfig(format!("path has no parent: {}", path.display()))
    })?;
    fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| HistoryError::InvalidConfig("path has no file name".to_string()))?;
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        counter
    );
    let tmp_path = dir.join(tmp_name);

    let result: std::io::Result<()> = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        before_rename(&tmp_path);
        fs::rename(&tmp_path, path)?;
        let dir_file = File::open(dir)?;
        dir_file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = result {
        let _ = fs::remove_file(&tmp_path);
        return Err(io_err(path, err));
    }
    Ok(())
}

/// Advisory cross-process lock backed by `File::lock` (flock on Linux).
pub(crate) struct ProcessLock {
    file: File,
}

impl ProcessLock {
    pub(crate) fn acquire(lock_path: &Path) -> Result<Self, HistoryError> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(lock_path).map_err(|e| io_err(lock_path, e))?;
        file.lock().map_err(|e| io_err(lock_path, e))?;
        Ok(Self { file })
    }
}

impl Drop for ProcessLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Move a corrupt history file to a `.corrupt` sibling without losing data.
pub(crate) fn quarantine_corrupt(file: &Path) -> Result<PathBuf, HistoryError> {
    let dir = file.parent().ok_or_else(|| {
        HistoryError::InvalidConfig(format!("path has no parent: {}", file.display()))
    })?;
    let file_name = file
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| HistoryError::InvalidConfig("path has no file name".to_string()))?;
    let mut target = dir.join(format!("{file_name}.corrupt"));
    let mut suffix = 1u64;
    while target.exists() {
        target = dir.join(format!("{file_name}.corrupt.{suffix}"));
        suffix += 1;
    }
    fs::rename(file, &target).map_err(|e| io_err(file, e))?;
    if let Ok(dir_file) = File::open(dir) {
        let _ = dir_file.sync_all();
    }
    Ok(target)
}

pub(crate) fn history_file_in(dir: &Path) -> PathBuf {
    dir.join(HISTORY_FILE_NAME)
}

pub(crate) fn history_lock_in(dir: &Path) -> PathBuf {
    dir.join(HISTORY_LOCK_FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64 as TestCounter;

    static TEST_DIR_COUNTER: TestCounter = TestCounter::new(0);

    fn test_dir(tag: &str) -> PathBuf {
        let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "glint-history-storage-{}-{tag}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_write_stages_temp_then_renames() {
        let dir = test_dir("rename");
        let path = dir.join(HISTORY_FILE_NAME);
        atomic_write(&path, b"old\n").unwrap();

        let mut observed_tmp: Option<PathBuf> = None;
        let mut observed_tmp_content: Option<Vec<u8>> = None;
        let mut observed_old_content: Option<Vec<u8>> = None;
        atomic_write_with(&path, b"new-content\n", |tmp| {
            observed_tmp = Some(tmp.to_path_buf());
            assert_eq!(tmp.parent(), Some(dir.as_path()));
            assert!(tmp.file_name().unwrap().to_string_lossy().ends_with(".tmp"));
            observed_tmp_content = Some(fs::read(tmp).unwrap());
            observed_old_content = Some(fs::read(&path).unwrap());
        })
        .unwrap();

        let tmp = observed_tmp.expect("hook must observe temp file");
        assert_eq!(observed_tmp_content.unwrap(), b"new-content\n");
        // Before rename the destination still holds the previous complete file.
        assert_eq!(observed_old_content.unwrap(), b"old\n");
        // After return the destination is the new complete file and temp is gone.
        assert_eq!(fs::read(&path).unwrap(), b"new-content\n");
        assert!(!tmp.exists());
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no .tmp files may remain");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_write_failure_keeps_destination_and_removes_temp() {
        let dir = test_dir("failure");
        // Renaming a file over an existing directory fails; destination stays.
        let destination_dir = dir.join("not-a-file");
        fs::create_dir(&destination_dir).unwrap();
        let err = atomic_write(&destination_dir, b"payload").unwrap_err();
        assert!(matches!(err, HistoryError::Io { .. }));
        assert!(destination_dir.is_dir());
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file must be cleaned on failure");
        fs::remove_dir_all(&dir).unwrap();
    }
}

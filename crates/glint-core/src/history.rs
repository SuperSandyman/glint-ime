//! One asynchronous writer per history file shared by all input contexts.
use glint_history::{
    compute_score, now_unix_ms, AsyncHistory, AsyncRecordStatus, CommitKind, HistoryConfig,
    HistoryStore, HistoryWarning,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Keep one shared writer alive per history file. Retaining a strong reference
// lets the last session drop without joining/flushing on the event-loop
// thread, and guarantees the next session reuses the same writer instead of
// racing another writer on the same history.jsonl.
static WRITERS: Mutex<Vec<(PathBuf, Arc<AsyncHistory>)>> = Mutex::new(Vec::new());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub reading: String,
    pub surface: String,
    pub timestamp_secs: u64,
}

pub struct History {
    path: Option<PathBuf>,
    enabled: bool,
    max_entries: usize,
    writer: Option<Arc<AsyncHistory>>,
    memory: Vec<HistoryEntry>,
    corrupt_backup: Option<PathBuf>,
}

impl History {
    pub fn in_memory(enabled: bool, max_entries: usize) -> Self {
        Self::load(None, enabled, max_entries)
    }
    pub fn load(path: Option<PathBuf>, enabled: bool, max_entries: usize) -> Self {
        let mut h = Self {
            path,
            enabled,
            max_entries: max_entries.max(1),
            writer: None,
            memory: vec![],
            corrupt_backup: None,
        };
        h.set_enabled(enabled);
        h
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
        if !enabled {
            self.writer = None;
            return;
        }
        let Some(path) = self.path.as_ref() else {
            return;
        };
        if self.writer.is_some() {
            return;
        }
        let mut writers = lock_unpoisoned(&WRITERS);
        if let Some(w) = writers
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, w)| Arc::clone(w))
        {
            self.writer = Some(w);
            return;
        }
        let Some(dir) = path.parent() else { return };
        let cfg = HistoryConfig::with_dir(dir).max_entries(self.max_entries);
        match HistoryStore::open(cfg) {
            Ok((store, warnings)) => {
                for w in warnings {
                    if let HistoryWarning::CorruptFileQuarantined {
                        quarantine_path, ..
                    } = w
                    {
                        self.corrupt_backup = Some(quarantine_path.into());
                    }
                }
                let w = Arc::new(AsyncHistory::spawn(Arc::new(store), 128));
                writers.push((path.clone(), Arc::clone(&w)));
                self.writer = Some(w);
            }
            Err(_) => {
                self.enabled = false;
                eprintln!("glint: history unavailable");
            }
        }
    }
    pub fn set_max_entries(&mut self, max: usize) {
        self.max_entries = max.max(1);
        if let Some(w) = &self.writer {
            let _ = w.store().set_capacity(self.max_entries);
        }
        self.memory
            .drain(..self.memory.len().saturating_sub(self.max_entries));
    }
    pub fn entries(&self) -> Vec<HistoryEntry> {
        let Some(w) = &self.writer else {
            return self.memory.clone();
        };
        let mut rows: Vec<_> = w
            .store()
            .entries()
            .into_iter()
            .map(|e| HistoryEntry {
                reading: e.reading,
                surface: e.surface,
                timestamp_secs: e.last_ms / 1000,
            })
            .collect();
        rows.sort_by_key(|e| e.timestamp_secs);
        rows
    }
    pub fn record(&mut self, reading: &str, surface: &str, secs: u64, sensitive: bool) -> bool {
        self.record_selection(
            reading,
            surface,
            secs.saturating_mul(1000),
            sensitive,
            false,
        )
    }
    pub fn record_selection(
        &mut self,
        reading: &str,
        surface: &str,
        ms: u64,
        sensitive: bool,
        corrected: bool,
    ) -> bool {
        if !self.enabled || sensitive || reading.is_empty() || surface.is_empty() {
            return false;
        }
        if let Some(w) = &self.writer {
            let kind = if corrected {
                CommitKind::CorrectionExplicitSelection
            } else {
                CommitKind::ExplicitSelection
            };
            return matches!(
                w.record_commit_async(reading, surface, kind, sensitive, ms),
                Ok(AsyncRecordStatus::Enqueued)
            );
        }
        self.memory.push(HistoryEntry {
            reading: reading.into(),
            surface: surface.into(),
            timestamp_secs: ms / 1000,
        });
        self.set_max_entries(self.max_entries);
        true
    }
    pub fn score(&self, reading: &str, surface: &str, secs: u64, sensitive: bool) -> f64 {
        if !self.enabled || sensitive {
            return 0.;
        }
        let now = secs.saturating_mul(1000);
        if let Some(w) = &self.writer {
            return w.store().score(reading, surface, now);
        }
        self.memory
            .iter()
            .filter(|e| e.reading == reading && e.surface == surface)
            .map(|e| compute_score(1, e.timestamp_secs.saturating_mul(1000), now, 30.))
            .fold(0.0, |total, value| total + value)
    }
    pub fn save(&self) -> Result<(), glint_history::HistoryError> {
        if let Some(w) = &self.writer {
            w.flush()?;
        }
        Ok(())
    }
    pub fn reset(&mut self) {
        self.memory.clear();
        if let Some(w) = &self.writer {
            let _ = w.flush();
            let _ = w.store().reset();
        }
    }
    pub fn now_secs() -> u64 {
        now_unix_ms() / 1000
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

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
    fn legacy_commits_and_new_selections_share_one_writer() {
        let dir = temp_dir("upgrade");
        let path = dir.join("history.jsonl");
        fs::write(&path, r#"{"reading":"きょう","surface":"今日","timestamp":100}"#).unwrap();
        let mut a = History::load(Some(path.clone()), true, 100);
        let mut b = History::load(Some(path.clone()), true, 100);
        assert_eq!(a.score("きょう", "今日", 100, false), 1.0);
        assert!(a.record("きょう", "今日", 101, false));
        assert!(b.record("きょう", "京", 102, false));
        b.save().unwrap();
        assert!(b.score("きょう", "今日", 103, false) > a.score("きょう", "京", 103, false));
        drop((a,b));
        let c = History::load(Some(path), true, 100);
        assert_eq!(c.entries().len(), 2);
        assert!(c.corrupt_backup_path().is_none());
    }

    #[test]
    fn records_scores_and_caps_entries() {
        let dir = temp_dir("basic");
        let path = dir.join("history.jsonl");
        let mut h = History::load(Some(path.clone()), true, 2);
        assert!(h.record("きょう", "今日", 100, false));
        assert!(h.record("かんじ", "漢字", 101, false));
        assert!(h.record("へんかん", "変換", 102, false));
        h.save().unwrap();
        assert_eq!(h.entries().len(), 2);
        assert!(h.score("きょう", "今日", 200, false) == 0.0);
        assert!(h.score("へんかん", "変換", 102, false) > 0.0);
        // Reload from disk preserves entries.
        drop(h);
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
        h.save().unwrap();
        assert!(path.exists());
    }

    #[test]
    fn last_session_drop_is_non_blocking_and_records_survive_without_duplicate_writer() {
        let dir = temp_dir("drop");
        let path = dir.join("history.jsonl");
        let mut h = History::load(Some(path.clone()), true, 1000);
        for i in 0..64u64 {
            assert!(h.record(&format!("よみ{i}"), &format!("表記{i}"), 100 + i, false));
        }
        let started = std::time::Instant::now();
        drop(h);
        let drop_elapsed = started.elapsed();
        assert!(
            drop_elapsed < std::time::Duration::from_millis(100),
            "last session drop blocked for {drop_elapsed:?}"
        );

        // The shared writer is reused, drained explicitly by save(), and no
        // second writer is created for the same path.
        let c = History::load(Some(path.clone()), true, 1000);
        let writer_count = lock_unpoisoned(&WRITERS)
            .iter()
            .filter(|(p, _)| p == &path)
            .count();
        assert_eq!(writer_count, 1, "same history file must keep one writer");
        c.save().unwrap();
        assert_eq!(c.entries().len(), 64);
        assert!(c.score("よみ7", "表記7", 1000, false) > 0.0);
        drop(c);

        let reopened = History::load(Some(path), true, 1000);
        reopened.save().unwrap();
        assert_eq!(reopened.entries().len(), 64);
    }

    #[test]
    fn reset_clears_and_saves() {
        let dir = temp_dir("reset");
        let path = dir.join("history.jsonl");
        let mut h = History::load(Some(path.clone()), true, 10);
        h.record("きょう", "今日", 1, false);
        h.reset();
        assert!(h.entries().is_empty());
        drop(h);
        let reloaded = History::load(Some(path), true, 10);
        assert!(reloaded.entries().is_empty());
    }
}

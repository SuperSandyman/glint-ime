//! Synchronous thread-safe history store and its non-blocking async writer.

use crate::storage::{
    atomic_write, history_file_in, history_lock_in, parse_entries, quarantine_corrupt,
    serialize_entries, EntryKey, ProcessLock,
};
use crate::types::{
    compute_score, io_err, validate_field, AsyncRecordStatus, CommitKind,
    HistoryConfig, HistoryEntry, HistoryError, HistoryWarning, RecordOutcome, ScoredEntry,
    SkipReason,
};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, sync_channel, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

/// Lock without turning a prior panic into a permanent failure. A poisoned
/// mutex only means some thread panicked while holding it; callers still
/// recover the state and continue serving the remaining records.
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Entries with a score below this are removed by periodic `maintenance`.
pub const MIN_RETAINED_SCORE: f64 = 1e-6;
/// Hard guard for reading an unexpectedly huge history file on open.
const MAX_LOAD_BYTES: u64 = 64 * 1024 * 1024;

struct Inner {
    config: HistoryConfig,
    entries: BTreeMap<EntryKey, HistoryEntry>,
    warnings: Vec<HistoryWarning>,
    write_count: u64,
    last_write_bytes: u64,
}

/// Thread-safe local history store.
///
/// All public methods take `&self`; synchronization uses an in-process mutex
/// plus an advisory process lock file, and every persistence step writes a
/// temp file in the history directory, fsyncs it, renames it over
/// `history.jsonl`, then fsyncs the directory.
pub struct HistoryStore {
    dir: PathBuf,
    file: PathBuf,
    lock_path: PathBuf,
    writer: Mutex<()>,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for HistoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryStore")
            .field("dir", &self.dir)
            .field("file", &self.file)
            .finish()
    }
}

impl HistoryStore {
    /// Open (or safely initialize) the store.
    ///
    /// Corrupt files are moved to `history.jsonl.corrupt` (or `.corrupt.N`)
    /// and an empty store is returned together with a warning.
    pub fn open(config: HistoryConfig) -> Result<(Self, Vec<HistoryWarning>), HistoryError> {
        config.validate()?;
        let dir = config.history_dir()?;
        fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
        let file = history_file_in(&dir);
        let lock_path = history_lock_in(&dir);
        let mut warnings = Vec::new();
        let mut entries: BTreeMap<EntryKey, HistoryEntry> = BTreeMap::new();

        {
            let _lock = ProcessLock::acquire(&lock_path)?;
            if file.exists() {
                let meta = fs::metadata(&file).map_err(|e| io_err(&file, e))?;
                if meta.len() > MAX_LOAD_BYTES {
                    let reason = format!(
                        "file size {} exceeds load guard {} bytes",
                        meta.len(),
                        MAX_LOAD_BYTES
                    );
                    let quarantine = quarantine_corrupt(&file)?;
                    warnings.push(HistoryWarning::CorruptFileQuarantined {
                        path: file.display().to_string(),
                        quarantine_path: quarantine.display().to_string(),
                        reason,
                    });
                } else {
                    let bytes = fs::read(&file).map_err(|e| io_err(&file, e))?;
                    match parse_entries(&bytes) {
                        Ok(parsed) => entries = parsed,
                        Err(reason) => {
                            let quarantine = quarantine_corrupt(&file)?;
                            warnings.push(HistoryWarning::CorruptFileQuarantined {
                                path: file.display().to_string(),
                                quarantine_path: quarantine.display().to_string(),
                                reason,
                            });
                        }
                    }
                }
            }
        }

        let store = Self {
            dir,
            file,
            lock_path,
            writer: Mutex::new(()),
            inner: Mutex::new(Inner {
                config,
                entries,
                warnings: warnings.clone(),
                write_count: 0,
                last_write_bytes: 0,
            }),
        };
        Ok((store, warnings))
    }

    /// Directory backing this store.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of `history.jsonl`.
    pub fn file_path(&self) -> &Path {
        &self.file
    }

    fn lock_inner(&self) -> MutexGuard<'_, Inner> {
        lock_unpoisoned(&self.inner)
    }

    fn writer_guard(&self) -> MutexGuard<'_, ()> {
        lock_unpoisoned(&self.writer)
    }

    pub fn set_capacity(&self, max: usize) -> Result<(), HistoryError> {
        self.lock_inner().config.max_entries = max.max(1);
        Ok(())
    }

    /// Current configuration snapshot.
    pub fn config(&self) -> HistoryConfig {
        self.lock_inner().config.clone()
    }

    /// Whether learning is enabled.
    pub fn enabled(&self) -> bool {
        self.lock_inner().config.enabled
    }

    /// Toggle learning on/off at runtime (does not rewrite persisted entries).
    pub fn set_enabled(&self, enabled: bool) -> Result<(), HistoryError> {
        self.lock_inner().config.enabled = enabled;
        Ok(())
    }

    /// Number of stored entries.
    pub fn len(&self) -> usize {
        self.lock_inner().entries.len()
    }

    /// True if no entries are stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of successful atomic persistence writes since open.
    pub fn write_count(&self) -> u64 {
        self.lock_inner().write_count
    }

    /// Bytes written by the latest successful persistence write.
    pub fn last_write_bytes(&self) -> u64 {
        self.lock_inner().last_write_bytes
    }

    /// Snapshot of stored entries in deterministic `(reading, surface)` order.
    pub fn entries(&self) -> Vec<HistoryEntry> {
        self.lock_inner().entries.values().cloned().collect()
    }

    /// Snapshot of accumulated warnings.
    pub fn warnings(&self) -> Vec<HistoryWarning> {
        self.lock_inner().warnings.clone()
    }

    /// Return and clear accumulated warnings.
    pub fn drain_warnings(&self) -> Vec<HistoryWarning> {
        let mut guard = self.lock_inner();
        std::mem::take(&mut guard.warnings)
    }

    pub(crate) fn push_warning(&self, warning: HistoryWarning) {
        self.lock_inner().warnings.push(warning);
    }

    /// Precondition check shared with the async writer.
    pub(crate) fn precheck_skip(&self, kind: CommitKind, sensitive: bool) -> Result<Option<SkipReason>, HistoryError> {
        let guard = self.lock_inner();
        Ok(skip_reason(&guard, kind, sensitive))
    }

    /// Record an explicit selection or an automatic outcome.
    ///
    /// Automatic completion/commit are never stored; sensitive input and
    /// disabled learning are skipped; `now_ms` is supplied by the caller so
    /// behavior is deterministic in tests. Persistence is atomic and the
    /// in-memory state changes only after the file has been replaced.
    pub fn record_commit(
        &self,
        reading: &str,
        surface: &str,
        kind: CommitKind,
        sensitive: bool,
        now_ms: u64,
    ) -> Result<RecordOutcome, HistoryError> {
        validate_field("reading", reading)?;
        validate_field("surface", surface)?;

        let _writer = self.writer_guard();
        let guard = self.lock_inner();
        if let Some(reason) = skip_reason(&guard, kind, sensitive) {
            return Ok(RecordOutcome::Skipped(reason));
        }

        let max_entries = guard.config.max_entries;
        let half_life = guard.config.decay_half_life_days;
        let max_file_bytes = guard.config.max_file_bytes;

        let mut next_entries = guard.entries.clone();
        drop(guard); // Scoring and enqueue must not wait for serialization or fsync.
        let key = (reading.to_string(), surface.to_string());
        let count;
        {
            let entry = next_entries.entry(key.clone()).or_insert_with(|| HistoryEntry {
                reading: key.0.clone(),
                surface: key.1.clone(),
                count: 0,
                correction_count: 0,
                first_ms: now_ms,
                last_ms: now_ms,
                last_correction_ms: None,
            });
            entry.count = entry.count.saturating_add(1);
            entry.first_ms = entry.first_ms.min(now_ms);
            entry.last_ms = entry.last_ms.max(now_ms);
            if kind.is_correction() {
                entry.correction_count = entry.correction_count.saturating_add(1);
                entry.last_correction_ms = Some(
                    entry
                        .last_correction_ms
                        .map(|prev| prev.max(now_ms))
                        .unwrap_or(now_ms),
                );
            }
            count = entry.count;
        }
        let evicted = trim_to_capacity(&mut next_entries, max_entries, now_ms, half_life);

        let bytes = serialize_entries(&next_entries)?;
        let needed = bytes.len() as u64;
        if needed > max_file_bytes {
            self.lock_inner().warnings.push(HistoryWarning::StorageLimitExceeded {
                needed_bytes: needed,
                limit_bytes: max_file_bytes,
            });
            return Err(HistoryError::StorageLimitExceeded {
                needed_bytes: needed,
                limit_bytes: max_file_bytes,
            });
        }

        {
            let _plock = ProcessLock::acquire(&self.lock_path)?;
            atomic_write(&self.file, &bytes)?;
        }
        let mut guard = self.lock_inner();
        guard.entries = next_entries;
        guard.write_count = guard.write_count.saturating_add(1);
        guard.last_write_bytes = needed;
        Ok(RecordOutcome::Recorded { count, evicted })
    }

    /// Convenience: record an explicit (non-correction) user selection.
    pub fn record_explicit_selection(
        &self,
        reading: &str,
        surface: &str,
        sensitive: bool,
        now_ms: u64,
    ) -> Result<RecordOutcome, HistoryError> {
        self.record_commit(reading, surface, CommitKind::ExplicitSelection, sensitive, now_ms)
    }

    /// Convenience: record an explicit typo-correction selection.
    pub fn record_correction_explicit_selection(
        &self,
        reading: &str,
        surface: &str,
        sensitive: bool,
        now_ms: u64,
    ) -> Result<RecordOutcome, HistoryError> {
        self.record_commit(
            reading,
            surface,
            CommitKind::CorrectionExplicitSelection,
            sensitive,
            now_ms,
        )
    }

    /// Rank adjustment value: frequency × recency decay, no layering.
    ///
    /// Returns `0.0` when learning is disabled or the pair is unknown.
    pub fn score(&self, reading: &str, surface: &str, now_ms: u64) -> f64 {
        self.score_with_sensitivity(reading, surface, now_ms, false)
    }

    /// Like [`HistoryStore::score`], but returns `0.0` immediately when
    /// `sensitive` is true (protected input / password field).
    pub fn score_with_sensitivity(
        &self,
        reading: &str,
        surface: &str,
        now_ms: u64,
        sensitive: bool,
    ) -> f64 {
        if sensitive {
            return 0.0;
        }
        let guard = self.lock_inner();
        if !guard.config.enabled {
            return 0.0;
        }
        let key = (reading.to_string(), surface.to_string());
        guard
            .entries
            .get(&key)
            .map(|e| compute_score(e.count, e.last_ms, now_ms, guard.config.decay_half_life_days))
            .unwrap_or(0.0)
    }

    /// Score all surfaces for one reading, descending. Sensitive input yields
    /// an empty result.
    pub fn lookup(&self, reading: &str, now_ms: u64, sensitive: bool) -> Vec<ScoredEntry> {
        if sensitive {
            return Vec::new();
        }
        let guard = self.lock_inner();
        if !guard.config.enabled {
            return Vec::new();
        }
        let half_life = guard.config.decay_half_life_days;
        let mut out: Vec<ScoredEntry> = guard
            .entries
            .values()
            .filter(|e| e.reading == reading)
            .map(|e| ScoredEntry {
                reading: e.reading.clone(),
                surface: e.surface.clone(),
                score: compute_score(e.count, e.last_ms, now_ms, half_life),
                count: e.count,
                last_ms: e.last_ms,
            })
            .collect();
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| b.last_ms.cmp(&a.last_ms))
                .then_with(|| a.surface.cmp(&b.surface))
        });
        out
    }

    /// Clear all entries and atomically persist an empty history file.
    /// Works even when learning is disabled.
    pub fn reset(&self) -> Result<(), HistoryError> {
        let _writer = self.writer_guard();
        let mut guard = self.lock_inner();
        {
            let _plock = ProcessLock::acquire(&self.lock_path)?;
            atomic_write(&self.file, &[])?;
        }
        guard.entries.clear();
        guard.write_count = guard.write_count.saturating_add(1);
        guard.last_write_bytes = 0;
        Ok(())
    }

    /// Periodic maintenance: enforce `max_entries` and drop entries whose
    /// decayed score is below `min_score`. Returns the number of pruned
    /// entries. Skipped while learning is disabled.
    pub fn prune(&self, now_ms: u64, min_score: f64) -> Result<usize, HistoryError> {
        let _writer = self.writer_guard();
        let mut guard = self.lock_inner();
        if !guard.config.enabled {
            return Ok(0);
        }
        let half_life = guard.config.decay_half_life_days;
        let max_entries = guard.config.max_entries;
        let max_file_bytes = guard.config.max_file_bytes;
        let mut next = guard.entries.clone();
        let before = next.len();
        next.retain(|_, e| compute_score(e.count, e.last_ms, now_ms, half_life) >= min_score);
        trim_to_capacity(&mut next, max_entries, now_ms, half_life);
        if next.len() == before {
            return Ok(0);
        }
        let bytes = serialize_entries(&next)?;
        let needed = bytes.len() as u64;
        if needed > max_file_bytes {
            guard.warnings.push(HistoryWarning::StorageLimitExceeded {
                needed_bytes: needed,
                limit_bytes: max_file_bytes,
            });
            return Err(HistoryError::StorageLimitExceeded {
                needed_bytes: needed,
                limit_bytes: max_file_bytes,
            });
        }
        {
            let _plock = ProcessLock::acquire(&self.lock_path)?;
            atomic_write(&self.file, &bytes)?;
        }
        let removed = before - next.len();
        guard.entries = next;
        guard.write_count = guard.write_count.saturating_add(1);
        guard.last_write_bytes = needed;
        Ok(removed)
    }

    /// Standard periodic decay maintenance using [`MIN_RETAINED_SCORE`].
    pub fn maintenance(&self, now_ms: u64) -> Result<usize, HistoryError> {
        self.prune(now_ms, MIN_RETAINED_SCORE)
    }
}

fn skip_reason(inner: &Inner, kind: CommitKind, sensitive: bool) -> Option<SkipReason> {
    if !inner.config.enabled {
        Some(SkipReason::Disabled)
    } else if sensitive {
        Some(SkipReason::Sensitive)
    } else if kind.is_automatic() {
        Some(SkipReason::AutomaticNotRecorded)
    } else if inner.config.max_entries == 0 {
        Some(SkipReason::ZeroCapacity)
    } else {
        None
    }
}

/// Keep at most `max_entries` by evicting the lowest score (ties: older
/// `last_ms`, then lexicographically larger key) at `now_ms`.
fn trim_to_capacity(
    entries: &mut BTreeMap<EntryKey, HistoryEntry>,
    max_entries: usize,
    now_ms: u64,
    half_life_days: f64,
) -> usize {
    let mut evicted = 0;
    while entries.len() > max_entries {
        let worst_key = entries
            .iter()
            .min_by(|(ka, ea), (kb, eb)| {
                let sa = compute_score(ea.count, ea.last_ms, now_ms, half_life_days);
                let sb = compute_score(eb.count, eb.last_ms, now_ms, half_life_days);
                sa.partial_cmp(&sb)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| ea.last_ms.cmp(&eb.last_ms))
                    .then_with(|| kb.cmp(ka))
            })
            .map(|(k, _)| k.clone());
        match worst_key {
            Some(k) => {
                entries.remove(&k);
                evicted += 1;
            }
            None => break,
        }
    }
    evicted
}

enum AsyncCommand {
    Record {
        reading: String,
        surface: String,
        kind: CommitKind,
        sensitive: bool,
        now_ms: u64,
    },
    Flush(Sender<Result<(), HistoryError>>),
    Shutdown(Sender<Result<(), HistoryError>>),
}

/// Non-blocking asynchronous writer layered on a shared [`HistoryStore`].
///
/// Calls to [`AsyncHistory::record_commit_async`] only enqueue work with
/// `try_send`; the background worker performs the synchronous atomic write.
/// Use [`AsyncHistory::flush`] or [`AsyncHistory::shutdown`] to drain pending
/// work and surface any persistence errors.
pub struct AsyncHistory {
    store: Arc<HistoryStore>,
    tx: Option<SyncSender<AsyncCommand>>,
    handle: Option<JoinHandle<()>>,
    queue_capacity: usize,
}

impl AsyncHistory {
    /// Spawn the background writer. `queue_capacity` is clamped to at least 1.
    pub fn spawn(store: Arc<HistoryStore>, queue_capacity: usize) -> Self {
        let capacity = queue_capacity.max(1);
        let (tx, rx) = sync_channel::<AsyncCommand>(capacity);
        let worker_store = Arc::clone(&store);
        let handle = thread::Builder::new()
            .name("glint-history-async".to_string())
            .spawn(move || {
                let mut last_error: Option<HistoryError> = None;
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        AsyncCommand::Record {
                            reading,
                            surface,
                            kind,
                            sensitive,
                            now_ms,
                        } => {
                            if let Err(err) = worker_store.record_commit(
                                &reading, &surface, kind, sensitive, now_ms,
                            ) {
                                worker_store.push_warning(HistoryWarning::AsyncPersistFailed {
                                    message: err.to_string(),
                                });
                                last_error = Some(err);
                            }
                        }
                        AsyncCommand::Flush(reply) => {
                            let result = match last_error.take() {
                                Some(err) => Err(err),
                                None => Ok(()),
                            };
                            let _ = reply.send(result);
                        }
                        AsyncCommand::Shutdown(reply) => {
                            let result = match last_error.take() {
                                Some(err) => Err(err),
                                None => Ok(()),
                            };
                            let _ = reply.send(result);
                            break;
                        }
                    }
                }
            })
            .expect("failed to spawn glint-history async worker");
        Self {
            store,
            tx: Some(tx),
            handle: Some(handle),
            queue_capacity: capacity,
        }
    }

    /// Shared store reference (for reads such as `score` and `lookup`).
    pub fn store(&self) -> &Arc<HistoryStore> {
        &self.store
    }

    /// Configured queue capacity.
    pub fn queue_capacity(&self) -> usize {
        self.queue_capacity
    }

    /// Enqueue a commit without blocking the caller.
    ///
    /// Skip conditions (disabled, sensitive, automatic) are evaluated
    /// synchronously so they never enter the queue. A full queue drops the
    /// record, raises `AsyncQueueFull`, and returns `DroppedQueueFull`.
    pub fn record_commit_async(
        &self,
        reading: &str,
        surface: &str,
        kind: CommitKind,
        sensitive: bool,
        now_ms: u64,
    ) -> Result<AsyncRecordStatus, HistoryError> {
        validate_field("reading", reading)?;
        validate_field("surface", surface)?;
        if let Some(reason) = self.store.precheck_skip(kind, sensitive)? {
            return Ok(AsyncRecordStatus::Skipped(reason));
        }
        let tx = self.tx.as_ref().ok_or(HistoryError::AsyncClosed)?;
        let cmd = AsyncCommand::Record {
            reading: reading.to_string(),
            surface: surface.to_string(),
            kind,
            sensitive,
            now_ms,
        };
        match tx.try_send(cmd) {
            Ok(()) => Ok(AsyncRecordStatus::Enqueued),
            Err(TrySendError::Full(_)) => {
                self.store.push_warning(HistoryWarning::AsyncQueueFull);
                Ok(AsyncRecordStatus::DroppedQueueFull)
            }
            Err(TrySendError::Disconnected(_)) => Err(HistoryError::AsyncClosed),
        }
    }

    /// Block until all previously enqueued records have been processed. Any
    /// persistence error observed since the previous flush is returned.
    pub fn flush(&self) -> Result<(), HistoryError> {
        let tx = self.tx.as_ref().ok_or(HistoryError::AsyncClosed)?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(AsyncCommand::Flush(reply_tx))
            .map_err(|_| HistoryError::AsyncClosed)?;
        reply_rx.recv().map_err(|_| HistoryError::AsyncClosed)?
    }

    /// Flush pending records, stop the worker, and join it.
    pub fn shutdown(mut self) -> Result<(), HistoryError> {
        let result = match self.tx.take() {
            Some(tx) => {
                let (reply_tx, reply_rx) = mpsc::channel();
                match tx.send(AsyncCommand::Shutdown(reply_tx)) {
                    Ok(()) => reply_rx.recv().map_err(|_| HistoryError::AsyncClosed)?,
                    Err(_) => Err(HistoryError::AsyncClosed),
                }
            }
            None => Ok(()),
        };
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        result
    }
}

impl Drop for AsyncHistory {
    fn drop(&mut self) {
        // Never block the event-loop thread with fsync or join. Dropping the
        // sender closes the channel; the worker keeps draining already queued
        // records in FIFO order and then exits on Disconnected. Its JoinHandle
        // is intentionally detached unless the caller used `shutdown()`.
        self.tx.take();
        self.handle.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "glint-history-store-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn poisoned_inner_and_writer_locks_are_recovered() {
        let dir = test_dir("poison");
        let (store, _) = HistoryStore::open(HistoryConfig::with_dir(&dir)).unwrap();
        store
            .record_explicit_selection("あ", "亜", false, 10)
            .unwrap();
        let shared = Arc::new(store);
        let inner_store = Arc::clone(&shared);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = lock_unpoisoned(&inner_store.inner);
            panic!("poison inner");
        }));
        let writer_store = Arc::clone(&shared);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = lock_unpoisoned(&writer_store.writer);
            panic!("poison writer");
        }));
        assert!(shared.inner.is_poisoned());
        assert!(shared.writer.is_poisoned());

        // Operations still work after poisoning rather than failing forever.
        assert_eq!(shared.len(), 1);
        assert_eq!(shared.score("あ", "亜", 10), 1.0);
        shared.set_enabled(true).unwrap();
        shared
            .record_explicit_selection("い", "伊", false, 20)
            .unwrap();
        assert_eq!(shared.len(), 2);
        shared.reset().unwrap();
        assert_eq!(shared.len(), 0);
        drop(shared);
        let _ = fs::remove_dir_all(&dir);
    }
}

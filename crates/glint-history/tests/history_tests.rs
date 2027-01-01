use glint_history::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "glint-history-test-{}-{tag}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn config(dir: &TempDir) -> HistoryConfig {
    HistoryConfig::with_dir(&dir.path)
}

fn tmp_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|s| s.to_str()).map(|s| s.ends_with(".tmp")).unwrap_or(false))
        .collect()
}

const T0: u64 = 1_800_000_000_000; // synthetic timestamp
const DAY_MS: u64 = 86_400_000;

#[test]
fn explicit_selection_is_recorded_scored_and_reopened() {
    let dir = TempDir::new("basic");
    let cfg = config(&dir).max_entries(10).decay_half_life_days(30.0);
    let (store, warnings) = HistoryStore::open(cfg.clone()).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(store.write_count(), 0);

    let out = store
        .record_explicit_selection("てすと", "テスト", false, T0)
        .unwrap();
    assert_eq!(out, RecordOutcome::Recorded { count: 1, evicted: 0 });
    let out = store
        .record_explicit_selection("てすと", "テスト", false, T0 + 1000)
        .unwrap();
    assert_eq!(out, RecordOutcome::Recorded { count: 2, evicted: 0 });

    let expected = compute_score(2, T0 + 1000, T0 + 1000, 30.0);
    assert!((store.score("てすと", "テスト", T0 + 1000) - expected).abs() < 1e-12);
    assert_eq!(store.score("てすと", "テスト", T0 + 1000), 2.0);
    assert_eq!(store.score("みじゅう", "未知", T0 + 1000), 0.0);
    assert_eq!(store.score("てすと", "テスト", T0 + 1000 + 30 * DAY_MS), 1.0);
    assert_eq!(store.score("てすと", "テスト", T0 + 1000 + 60 * DAY_MS), 0.5);

    let file = store.file_path().to_path_buf();
    assert_eq!(file, dir.path.join(HISTORY_FILE_NAME));
    let content = fs::read_to_string(&file).unwrap();
    assert_eq!(content.lines().count(), 1);
    assert!(content.contains("\"v\":1"));
    assert!(content.contains("てすと"));
    assert!(tmp_files(&dir.path).is_empty());

    // Reopen from disk.
    drop(store);
    let (reopened, warnings) = HistoryStore::open(cfg).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(reopened.len(), 1);
    let entry = &reopened.entries()[0];
    assert_eq!(entry.reading, "てすと");
    assert_eq!(entry.surface, "テスト");
    assert_eq!(entry.count, 2);
    assert_eq!(entry.correction_count, 0);
    assert_eq!(entry.first_ms, T0);
    assert_eq!(entry.last_ms, T0 + 1000);
    assert_eq!(reopened.score("てすと", "テスト", T0 + 1000), 2.0);
}

#[test]
fn decay_half_life_is_configurable_and_frequency_affects_score() {
    let dir = TempDir::new("decay");
    let cfg = config(&dir).decay_half_life_days(7.0);
    let (store, _) = HistoryStore::open(cfg).unwrap();
    store.record_explicit_selection("あ", "亜", false, T0).unwrap();
    store.record_explicit_selection("あ", "亜", false, T0).unwrap();
    store.record_explicit_selection("い", "伊", false, T0).unwrap();
    assert_eq!(store.score("あ", "亜", T0), 2.0);
    assert_eq!(store.score("い", "伊", T0), 1.0);
    assert!((store.score("あ", "亜", T0 + 7 * DAY_MS) - 1.0).abs() < 1e-12);
    assert!((store.score("い", "伊", T0 + 7 * DAY_MS) - 0.5).abs() < 1e-12);
    // score is exactly count * 0.5^(age_days/half_life): no extra layering.
    let raw = 2.0 * 0.5_f64.powf((3 * DAY_MS) as f64 / DAY_MS as f64 / 7.0);
    assert!((store.score("あ", "亜", T0 + 3 * DAY_MS) - raw).abs() < 1e-12);
    // lookup returns descending order and includes correction subset.
    let ranked = store.lookup("あ", T0, false);
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].surface, "亜");
    assert!(store.lookup("い", T0, false)[0].score < store.lookup("あ", T0, false)[0].score);
}

#[test]
fn capacity_limit_evicts_lowest_scored_entries_and_zero_capacity_skips() {
    let dir = TempDir::new("capacity");
    let cfg = config(&dir).max_entries(3).decay_half_life_days(30.0);
    let (store, _) = HistoryStore::open(cfg.clone()).unwrap();
    for (i, (reading, surface)) in [
        ("いち", "一"),
        ("に", "二"),
        ("さん", "三"),
        ("よん", "四"),
        ("ご", "五"),
    ]
    .iter()
    .enumerate()
    {
        let out = store
            .record_explicit_selection(reading, surface, false, T0 + i as u64 * 1000)
            .unwrap();
        match out {
            RecordOutcome::Recorded { evicted, .. } => {
                if i >= 3 {
                    assert_eq!(evicted, 1, "each record beyond cap evicts one");
                }
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    assert_eq!(store.len(), 3);
    let mut surfaces: Vec<String> = store.entries().into_iter().map(|e| e.surface).collect();
    surfaces.sort();
    assert_eq!(surfaces, vec!["三", "五", "四"]);
    assert!(store.score("いち", "一", T0 + 5000) == 0.0);

    // Reopen honours cap and contents.
    drop(store);
    let (reopened, _) = HistoryStore::open(cfg).unwrap();
    assert_eq!(reopened.len(), 3);
    assert_eq!(reopened.score("ご", "五", T0 + 4000), 1.0);

    // Zero capacity skips honestly without writing a file.
    let zero_dir = TempDir::new("zero-capacity");
    let zero_cfg = config(&zero_dir).max_entries(0);
    let (zero_store, _) = HistoryStore::open(zero_cfg).unwrap();
    let out = zero_store
        .record_explicit_selection("あ", "亜", false, T0)
        .unwrap();
    assert_eq!(out, RecordOutcome::Skipped(SkipReason::ZeroCapacity));
    assert_eq!(zero_store.len(), 0);
    assert!(!zero_dir.path.join(HISTORY_FILE_NAME).exists());
}

#[test]
fn periodic_decay_maintenance_prunes_stale_entries() {
    let dir = TempDir::new("prune");
    let cfg = config(&dir).decay_half_life_days(1.0);
    let (store, _) = HistoryStore::open(cfg).unwrap();
    store.record_explicit_selection("ふるい", "古い", false, T0).unwrap();
    store
        .record_explicit_selection("あたらしい", "新しい", false, T0 + 100 * DAY_MS)
        .unwrap();
    let removed = store.prune(T0 + 100 * DAY_MS, 1e-3).unwrap();
    assert_eq!(removed, 1);
    assert_eq!(store.len(), 1);
    assert_eq!(store.entries()[0].reading, "あたらしい");
    assert_eq!(store.score("ふるい", "古い", T0 + 100 * DAY_MS), 0.0);
    let (reopened, _) = HistoryStore::open(config(&dir).decay_half_life_days(1.0)).unwrap();
    assert_eq!(reopened.len(), 1);

    // maintenance removes entries whose decayed score is below MIN_RETAINED_SCORE
    let removed = reopened.maintenance(T0 + 100 * DAY_MS + 70 * DAY_MS).unwrap();
    assert_eq!(removed, 1);
    assert_eq!(reopened.len(), 0);
}

#[test]
fn learning_off_stops_recording_and_lookup_without_touching_file() {
    let dir = TempDir::new("off");
    let (store, _) = HistoryStore::open(config(&dir)).unwrap();
    store.record_explicit_selection("あ", "亜", false, T0).unwrap();
    drop(store);
    let file = dir.path.join(HISTORY_FILE_NAME);
    let before = fs::read(&file).unwrap();

    let off_cfg = config(&dir).enabled(false);
    let (off_store, _) = HistoryStore::open(off_cfg).unwrap();
    assert!(!off_store.enabled());
    // Existing entries remain on disk but are not referenced while off.
    assert_eq!(off_store.len(), 1);
    assert_eq!(off_store.score("あ", "亜", T0), 0.0);
    assert!(off_store.lookup("あ", T0, false).is_empty());
    let out = off_store
        .record_explicit_selection("あ", "亜", false, T0 + 1)
        .unwrap();
    assert_eq!(out, RecordOutcome::Skipped(SkipReason::Disabled));
    assert_eq!(off_store.len(), 1);
    assert_eq!(fs::read(&file).unwrap(), before, "file must not change while off");
    assert_eq!(off_store.prune(T0 + 100 * DAY_MS, 0.0).unwrap(), 0);

    // Fresh isolated dir while off must not create a history file.
    let fresh = TempDir::new("off-fresh");
    let (fresh_store, _) = HistoryStore::open(config(&fresh).enabled(false)).unwrap();
    assert_eq!(
        fresh_store
            .record_explicit_selection("あ", "亜", false, T0)
            .unwrap(),
        RecordOutcome::Skipped(SkipReason::Disabled)
    );
    assert!(!fresh.path.join(HISTORY_FILE_NAME).exists());

    // Re-enable at runtime.
    off_store.set_enabled(true).unwrap();
    assert_eq!(off_store.score("あ", "亜", T0), 1.0);
    assert_eq!(
        off_store
            .record_explicit_selection("あ", "亜", false, T0 + 1)
            .unwrap(),
        RecordOutcome::Recorded { count: 2, evicted: 0 }
    );
}

#[test]
fn reset_clears_memory_and_disk_even_when_disabled() {
    let dir = TempDir::new("reset");
    let (store, _) = HistoryStore::open(config(&dir)).unwrap();
    store.record_explicit_selection("あ", "亜", false, T0).unwrap();
    store.record_explicit_selection("い", "伊", false, T0).unwrap();
    store.set_enabled(false).unwrap();
    store.reset().unwrap();
    assert_eq!(store.len(), 0);
    assert_eq!(fs::read(store.file_path()).unwrap(), Vec::<u8>::new());
    assert!(store.entries().is_empty());
    drop(store);
    let (reopened, warnings) = HistoryStore::open(config(&dir)).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(reopened.len(), 0);
    reopened.record_explicit_selection("う", "宇", false, T0 + 5).unwrap();
    let (again, _) = HistoryStore::open(config(&dir)).unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again.entries()[0].surface, "宇");
}

#[test]
fn sensitive_input_skips_record_and_reference() {
    let dir = TempDir::new("sensitive");
    let (store, _) = HistoryStore::open(config(&dir)).unwrap();
    store.record_explicit_selection("あ", "亜", false, T0).unwrap();

    let out = store
        .record_explicit_selection("ぱすわーど", "秘密", true, T0 + 1)
        .unwrap();
    assert_eq!(out, RecordOutcome::Skipped(SkipReason::Sensitive));
    assert_eq!(store.len(), 1);
    assert_eq!(store.score("あ", "亜", T0), 1.0);
    // Sensitive reference returns zero / empty even for recorded data.
    assert_eq!(store.score_with_sensitivity("あ", "亜", T0, true), 0.0);
    assert!(store.lookup("あ", T0, true).is_empty());
    assert_eq!(store.lookup("あ", T0, false).len(), 1);
    // Sensitive surface never reaches the file.
    let content = fs::read_to_string(store.file_path()).unwrap();
    assert!(!content.contains("秘密"));
    assert!(!content.contains("ぱすわーど"));

    // Only-sensitive usage on a fresh store must not create the history file.
    let fresh = TempDir::new("sensitive-fresh");
    let (fresh_store, _) = HistoryStore::open(config(&fresh)).unwrap();
    assert_eq!(
        fresh_store
            .record_explicit_selection("ぱす", "秘密", true, T0)
            .unwrap(),
        RecordOutcome::Skipped(SkipReason::Sensitive)
    );
    assert!(!fresh.path.join(HISTORY_FILE_NAME).exists());
}

#[test]
fn corrections_are_recorded_only_on_explicit_selection_and_automatic_is_never_recorded() {
    let dir = TempDir::new("correction");
    let (store, _) = HistoryStore::open(config(&dir)).unwrap();

    // Automatic outcomes must never write anything, not even create a file.
    for kind in [CommitKind::AutoCompletion, CommitKind::AutoCommit] {
        assert!(kind.is_automatic());
        let out = store
            .record_commit("てすと", "テスト", kind, false, T0)
            .unwrap();
        assert_eq!(out, RecordOutcome::Skipped(SkipReason::AutomaticNotRecorded));
    }
    assert_eq!(store.len(), 0);
    assert!(!dir.path.join(HISTORY_FILE_NAME).exists());

    // Explicit selection records normally.
    let out = store
        .record_explicit_selection("てすと", "テスト", false, T0)
        .unwrap();
    assert_eq!(out, RecordOutcome::Recorded { count: 1, evicted: 0 });
    assert_eq!(store.entries()[0].correction_count, 0);

    // Explicit typo-correction selection is recorded in correction stats.
    let out = store
        .record_correction_explicit_selection("てすと", "テスト", false, T0 + 10)
        .unwrap();
    assert_eq!(out, RecordOutcome::Recorded { count: 2, evicted: 0 });
    let entry = &store.entries()[0];
    assert_eq!(entry.count, 2);
    assert_eq!(entry.correction_count, 1);
    assert_eq!(entry.last_correction_ms, Some(T0 + 10));

    // Automatic after an existing entry never increments it.
    let out = store
        .record_commit(
            "てすと",
            "テスト",
            CommitKind::AutoCompletion,
            false,
            T0 + 20,
        )
        .unwrap();
    assert_eq!(out, RecordOutcome::Skipped(SkipReason::AutomaticNotRecorded));
    let entry = &store.entries()[0];
    assert_eq!(entry.count, 2);
    assert_eq!(entry.last_ms, T0 + 10);

    drop(store);
    let (reopened, _) = HistoryStore::open(config(&dir)).unwrap();
    let entry = &reopened.entries()[0];
    assert_eq!(entry.count, 2);
    assert_eq!(entry.correction_count, 1);
    assert_eq!(entry.last_correction_ms, Some(T0 + 10));
}

#[test]
fn storage_limit_is_reported_as_error_and_warning_without_partial_state() {
    let dir = TempDir::new("limit");
    let small = config(&dir).max_file_bytes(64);
    let (store, _) = HistoryStore::open(small).unwrap();
    let err = store
        .record_explicit_selection("とてもながいよみかた", "とても長い表記のテスト", false, T0)
        .unwrap_err();
    match err {
        HistoryError::StorageLimitExceeded { needed_bytes, limit_bytes } => {
            assert!(needed_bytes > limit_bytes);
            assert_eq!(limit_bytes, 64);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(store.len(), 0, "failed write must not mutate in-memory state");
    assert!(!dir.path.join(HISTORY_FILE_NAME).exists());
    let warnings = store.warnings();
    assert!(matches!(
        warnings.last(),
        Some(HistoryWarning::StorageLimitExceeded { .. })
    ));

    // Reopen with enough space and verify nothing leaked from the failed write.
    let (reopened, _) = HistoryStore::open(config(&dir)).unwrap();
    assert_eq!(reopened.len(), 0);
    reopened
        .record_explicit_selection("てすと", "テスト", false, T0)
        .unwrap();
    assert_eq!(reopened.len(), 1);
}

#[test]
fn corrupt_files_are_quarantined_and_safe_initialized() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("garbage", b"this is not json\n".to_vec()),
        ("truncated", b"{\"v\":1,\"reading\":\"a\"".to_vec()),
        (
            "unknown-schema",
            b"{\"v\":999,\"reading\":\"a\",\"surface\":\"b\",\"count\":1,\"correction_count\":0,\"first_ms\":1,\"last_ms\":1,\"last_correction_ms\":null}\n".to_vec(),
        ),
        (
            "bad-counts",
            b"{\"v\":1,\"reading\":\"a\",\"surface\":\"b\",\"count\":1,\"correction_count\":2,\"first_ms\":1,\"last_ms\":1,\"last_correction_ms\":null}\n".to_vec(),
        ),
        ("invalid-utf8", vec![0xff, 0xfe, 0xfd]),
        (
            "valid-then-bad",
            b"{\"v\":1,\"reading\":\"a\",\"surface\":\"b\",\"count\":1,\"correction_count\":0,\"first_ms\":1,\"last_ms\":1,\"last_correction_ms\":null}\nnot-json\n".to_vec(),
        ),
    ];
    for (tag, payload) in cases {
        let dir = TempDir::new(tag);
        let file = dir.path.join(HISTORY_FILE_NAME);
        fs::write(&file, &payload).unwrap();
        let (store, warnings) = HistoryStore::open(config(&dir)).unwrap();
        assert_eq!(store.len(), 0, "{tag}: corrupt data must not be used");
        let quarantine = dir.path.join(format!("{HISTORY_FILE_NAME}.corrupt"));
        assert!(quarantine.exists(), "{tag}: corrupt file must be quarantined");
        assert_eq!(fs::read(&quarantine).unwrap(), payload, "{tag}: bytes preserved");
        assert!(!file.exists(), "{tag}: original path cleared");
        assert_eq!(warnings.len(), 1);
        match &warnings[0] {
            HistoryWarning::CorruptFileQuarantined { quarantine_path, reason, .. } => {
                assert_eq!(Path::new(quarantine_path), quarantine.as_path());
                assert!(!reason.is_empty());
            }
            other => panic!("unexpected warning: {other:?}"),
        }
        // Store is usable and writes a fresh file.
        store
            .record_explicit_selection("あ", "亜", false, T0)
            .unwrap();
        assert_eq!(store.len(), 1);
        drop(store);
        let (reopened, warnings) = HistoryStore::open(config(&dir)).unwrap();
        assert!(warnings.is_empty(), "{tag}: fresh file is valid");
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened.entries()[0].surface, "亜");
        // A second quarantine does not overwrite the first one.
        drop(reopened);
        fs::write(&file, b"corrupt again\n").unwrap();
        let (_third, warnings2) = HistoryStore::open(config(&dir)).unwrap();
        assert_eq!(warnings2.len(), 1);
        let second = dir.path.join(format!("{HISTORY_FILE_NAME}.corrupt.1"));
        assert!(second.exists(), "{tag}: second quarantine uses .corrupt.1");
        assert_eq!(fs::read(&quarantine).unwrap(), payload);
    }
}

#[test]
fn leftover_temp_files_are_ignored_and_never_leave_tmp_after_writes() {
    let dir = TempDir::new("tmp");
    fs::write(dir.path.join(".history.jsonl.999.0.tmp"), b"partial junk").unwrap();
    let (store, warnings) = HistoryStore::open(config(&dir)).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(store.len(), 0);
    store
        .record_explicit_selection("あ", "亜", false, T0)
        .unwrap();
    let fresh_tmp = tmp_files(&dir.path);
    // Only the intentionally planted stale temp may exist.
    assert_eq!(fresh_tmp.len(), 1);
    assert_eq!(fresh_tmp[0].file_name().unwrap(), ".history.jsonl.999.0.tmp");
    let content = fs::read_to_string(store.file_path()).unwrap();
    assert_eq!(content.lines().count(), 1);
}

#[test]
fn concurrent_records_and_reopen_are_consistent() {
    let dir = TempDir::new("concurrent");
    let cfg = config(&dir).max_entries(1000);
    let (store, _) = HistoryStore::open(cfg.clone()).unwrap();
    let store = Arc::new(store);
    let threads = 8;
    let per_thread = 30usize;
    let mut handles = Vec::new();
    for t in 0..threads {
        let store = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            for i in 0..per_thread {
                let reading = format!("よみ{}", i % 10);
                let surface = format!("表記{}", i % 10);
                store
                    .record_explicit_selection(&reading, &surface, false, T0 + (t * 100 + i) as u64)
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(store.len(), 10);
    let total: u64 = store.entries().iter().map(|e| e.count).sum();
    assert_eq!(total, (threads * per_thread) as u64);
    assert!(tmp_files(&dir.path).is_empty());
    drop(store);
    let (reopened, warnings) = HistoryStore::open(cfg).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(reopened.len(), 10);
    let total: u64 = reopened.entries().iter().map(|e| e.count).sum();
    assert_eq!(total, (threads * per_thread) as u64);
    for entry in reopened.entries() {
        assert_eq!(entry.reading.replace("よみ", "表記"), entry.surface);
    }
}

#[test]
fn async_writer_is_non_blocking_flushes_and_persists() {
    let dir = TempDir::new("async");
    let (store, _) = HistoryStore::open(config(&dir)).unwrap();
    let store = Arc::new(store);
    let writer = AsyncHistory::spawn(Arc::clone(&store), 16);
    assert_eq!(writer.queue_capacity(), 16);

    // Skip statuses are returned synchronously.
    assert_eq!(
        writer
            .record_commit_async("あ", "亜", CommitKind::AutoCompletion, false, T0)
            .unwrap(),
        AsyncRecordStatus::Skipped(SkipReason::AutomaticNotRecorded)
    );
    assert_eq!(
        writer
            .record_commit_async("あ", "亜", CommitKind::ExplicitSelection, true, T0)
            .unwrap(),
        AsyncRecordStatus::Skipped(SkipReason::Sensitive)
    );

    let start = Instant::now();
    let mut enqueued = 0usize;
    for i in 0..40 {
        let reading = format!("あ{}", i % 5);
        let surface = format!("亜{}", i % 5);
        match writer
            .record_commit_async(
                &reading,
                &surface,
                CommitKind::ExplicitSelection,
                false,
                T0 + i as u64,
            )
            .unwrap()
        {
            AsyncRecordStatus::Enqueued => enqueued += 1,
            AsyncRecordStatus::DroppedQueueFull => {}
            other => panic!("unexpected async status: {other:?}"),
        }
    }
    let enqueue_elapsed = start.elapsed();
    assert!(enqueued >= 1);
    // Enqueueing must not wait for fsyncs; this is a generous upper bound.
    assert!(
        enqueue_elapsed < Duration::from_millis(500),
        "enqueueing blocked for {:?}",
        enqueue_elapsed
    );

    writer.flush().unwrap();
    let flushed_entries = store.entries();
    let flushed_total: u64 = flushed_entries.iter().map(|e| e.count).sum();
    assert_eq!(flushed_total as usize, enqueued);
    writer.shutdown().unwrap();

    let (reopened, warnings) = HistoryStore::open(config(&dir)).unwrap();
    assert!(warnings.is_empty());
    let total: u64 = reopened.entries().iter().map(|e| e.count).sum();
    assert_eq!(total as usize, enqueued);
    assert!(tmp_files(&dir.path).is_empty());
}

#[test]
fn async_drop_is_non_blocking_and_preserves_queued_records() {
    let dir = TempDir::new("async-drop");
    let (store, _) = HistoryStore::open(config(&dir).max_entries(1000)).unwrap();
    let store = Arc::new(store);
    let writer = AsyncHistory::spawn(Arc::clone(&store), 256);
    let count = 128usize;
    for i in 0..count {
        let reading = format!("よみ{:03}", i);
        let surface = format!("表記{:03}", i);
        assert_eq!(
            writer
                .record_commit_async(
                    &reading,
                    &surface,
                    CommitKind::ExplicitSelection,
                    false,
                    T0 + i as u64
                )
                .unwrap(),
            AsyncRecordStatus::Enqueued
        );
    }
    let started = Instant::now();
    drop(writer);
    let drop_elapsed = started.elapsed();
    assert!(
        drop_elapsed < Duration::from_millis(100),
        "dropping the last writer blocked for {drop_elapsed:?}"
    );

    // The detached worker must drain every already-queued record, then exit.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let total: u64 = store.entries().iter().map(|e| e.count).sum();
        if total == count as u64 {
            break;
        }
        assert!(Instant::now() < deadline, "queued records were lost on drop");
        thread::sleep(Duration::from_millis(5));
    }
    drop(store);
    let (reopened, warnings) = HistoryStore::open(config(&dir).max_entries(1000)).unwrap();
    assert!(warnings.is_empty());
    let total: u64 = reopened.entries().iter().map(|e| e.count).sum();
    assert_eq!(total, count as u64);
    assert!(tmp_files(&dir.path).is_empty());
}

#[test]
fn invalid_inputs_and_configs_are_rejected() {
    let dir = TempDir::new("invalid");
    let (store, _) = HistoryStore::open(config(&dir)).unwrap();
    assert!(matches!(
        store.record_explicit_selection("", "表面", false, T0),
        Err(HistoryError::InvalidInput(_))
    ));
    assert!(matches!(
        store.record_explicit_selection("よみ", "", false, T0),
        Err(HistoryError::InvalidInput(_))
    ));
    let long = "あ".repeat(MAX_FIELD_CHARS + 1);
    assert!(matches!(
        store.record_explicit_selection(&long, "表", false, T0),
        Err(HistoryError::InvalidInput(_))
    ));
    assert_eq!(
        store.score("", "", T0),
        0.0,
        "scores for unknown/empty keys are zero"
    );

    let bad_cfg = HistoryConfig::with_dir(&dir.path).decay_half_life_days(0.0);
    assert!(matches!(
        HistoryStore::open(bad_cfg),
        Err(HistoryError::InvalidConfig(_))
    ));
    let bad_cfg = HistoryConfig::with_dir(&dir.path).max_file_bytes(0);
    assert!(matches!(
        HistoryStore::open(bad_cfg),
        Err(HistoryError::InvalidConfig(_))
    ));
}

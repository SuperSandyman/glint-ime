//! Isolated smoke test for glint-history.
//!
//! Intended to be run with HOME/XDG_DATA_HOME pointing at a throwaway
//! directory. Uses synthetic strings only.
//! Prints a JSON summary of observed behavior.

use glint_history::*;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let explicit_data_home = args
        .windows(2)
        .find(|w| w[0] == "--data-home")
        .map(|w| PathBuf::from(&w[1]));

    let mut report = serde_json::Map::new();
    report.insert("synthetic_only".into(), true.into());

    // Resolve via XDG_DATA_HOME by default to exercise the real path logic.
    let cfg = match &explicit_data_home {
        Some(_) => HistoryConfig::default(),
        None => HistoryConfig::default(),
    };
    let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    report.insert(
        "xdg_data_home_isolated".into(),
        data_home
            .as_ref()
            .map(|p| p.to_string_lossy().starts_with("/tmp") || p.to_string_lossy().contains("artifacts"))
            .unwrap_or(false)
            .into(),
    );

    let (store, open_warnings) = HistoryStore::open(cfg.clone()).expect("open history");
    report.insert("open_warnings".into(), format!("{open_warnings:?}").into());
    report.insert(
        "history_dir".into(),
        store.dir().display().to_string().into(),
    );

    let t0 = 1_800_000_000_000u64;
    let r1 = store
        .record_explicit_selection("てすと", "テスト", false, t0)
        .unwrap();
    let r2 = store
        .record_correction_explicit_selection("てすと", "テスト", false, t0 + 1000)
        .unwrap();
    let auto = store
        .record_commit("てすと", "テスト", CommitKind::AutoCommit, false, t0 + 2000)
        .unwrap();
    let sensitive = store
        .record_explicit_selection("ぱすわーど", "秘密", true, t0 + 3000)
        .unwrap();
    report.insert("explicit_outcome".into(), format!("{r1:?}").into());
    report.insert("correction_outcome".into(), format!("{r2:?}").into());
    report.insert("auto_outcome".into(), format!("{auto:?}").into());
    report.insert("sensitive_outcome".into(), format!("{sensitive:?}").into());
    report.insert("score_now".into(), store.score("てすと", "テスト", t0).into());
    report.insert(
        "score_half_life".into(),
        store.score("てすと", "テスト", t0 + 30 * 86_400_000).into(),
    );
    report.insert(
        "sensitive_score".into(),
        store.score_with_sensitivity("てすと", "テスト", t0, true).into(),
    );

    // Async writer non-blocking path.
    let shared = Arc::new(store);
    let writer = AsyncHistory::spawn(Arc::clone(&shared), 8);
    let status = writer
        .record_commit_async("あさひ", "朝日", CommitKind::ExplicitSelection, false, t0 + 10)
        .unwrap();
    report.insert("async_status".into(), format!("{status:?}").into());
    writer.flush().unwrap();
    writer.shutdown().unwrap();
    report.insert("entries_after_async".into(), (shared.len() as u64).into());

    // Reopen.
    let (reopened, reopen_warnings) = HistoryStore::open(cfg.clone()).unwrap();
    report.insert(
        "reopen_entries".into(),
        (reopened.len() as u64).into(),
    );
    report.insert(
        "reopen_warnings".into(),
        format!("{reopen_warnings:?}").into(),
    );

    // Simulate corruption, reopen, verify quarantine and fresh initialization.
    fs::write(reopened.file_path(), b"corrupted synthetic line\n").unwrap();
    drop(reopened);
    let (recovered, corrupt_warnings) = HistoryStore::open(cfg.clone()).unwrap();
    report.insert(
        "corrupt_warnings".into(),
        format!("{corrupt_warnings:?}").into(),
    );
    let quarantine = recovered
        .file_path()
        .with_file_name("history.jsonl.corrupt");
    report.insert("quarantine_exists".into(), quarantine.exists().into());
    report.insert("entries_after_recovery".into(), (recovered.len() as u64).into());
    recovered.reset().unwrap();
    report.insert("entries_after_reset".into(), (recovered.len() as u64).into());
    report.insert(
        "history_file_bytes_after_reset".into(),
        (fs::read(recovered.file_path()).unwrap().len() as u64).into(),
    );

    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::Value::Object(report)).unwrap()
    );
}

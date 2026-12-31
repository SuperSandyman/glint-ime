//! glint-history — local-only IME selection history (W5).
//!
//! Features:
//! - records `(reading, surface)` with frequency and recency on explicit
//!   selections only; automatic completion / automatic commit are refused;
//! - skips both recording and lookups for sensitive input;
//! - scores with frequency × recency decay and no extra layering;
//! - persists to `$XDG_DATA_HOME/glint-ime/history/history.jsonl` using
//!   temp file + fsync + rename, with cross-process advisory locking;
//! - quarantines corrupt files to `.corrupt` and initializes safely;
//! - enforces `max_entries`, periodic decay maintenance, learning off and
//!   `reset()`;
//! - provides both a synchronous thread-safe API and a non-blocking async
//!   writer.
//!
//! The score returned here is a separate ranking adjustment value and is not
//! mixed with model/dictionary scores.

mod storage;
mod store;
mod types;

pub use storage::atomic_write;
pub use store::{AsyncHistory, HistoryStore, MIN_RETAINED_SCORE};
pub use types::{
    compute_score, decay_factor, default_history_dir, now_unix_ms, xdg_data_home, AsyncRecordStatus,
    CommitKind, HistoryConfig, HistoryEntry, HistoryError, HistoryWarning, RecordOutcome,
    ScoredEntry, SkipReason, DEFAULT_DECAY_HALF_LIFE_DAYS, DEFAULT_MAX_ENTRIES,
    DEFAULT_MAX_FILE_BYTES, HISTORY_FILE_NAME, HISTORY_LOCK_FILE_NAME, HISTORY_SCHEMA_VERSION,
    MAX_FIELD_CHARS,
};

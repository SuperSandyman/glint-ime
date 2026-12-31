//! Core types for glint-history: configuration, selection kinds, outcomes and errors.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// Schema version written to every JSONL record.
pub const HISTORY_SCHEMA_VERSION: u32 = 1;
/// Default capacity of the history store.
pub const DEFAULT_MAX_ENTRIES: usize = 10_000;
/// Default half life for recency decay.
pub const DEFAULT_DECAY_HALF_LIFE_DAYS: f64 = 30.0;
/// Default maximum size of `history.jsonl`.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum number of characters accepted for a reading or a surface.
pub const MAX_FIELD_CHARS: usize = 1024;

/// Configuration for a local history store.
///
/// The store never writes outside `dir` (or `$XDG_DATA_HOME/glint-ime/history`
/// when `dir` is `None`).
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryConfig {
    /// Maximum number of distinct `(reading, surface)` entries retained.
    pub max_entries: usize,
    /// Recency decay half life in days. Must be finite and greater than zero.
    pub decay_half_life_days: f64,
    /// Learning switch. When false, recording and lookups are skipped.
    pub enabled: bool,
    /// Hard upper bound for the serialized history file in bytes.
    pub max_file_bytes: u64,
    /// Explicit history directory (used by tests and isolated profiles).
    /// When `None`, `$XDG_DATA_HOME/glint-ime/history` is used.
    pub dir: Option<PathBuf>,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            decay_half_life_days: DEFAULT_DECAY_HALF_LIFE_DAYS,
            enabled: true,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            dir: None,
        }
    }
}

impl HistoryConfig {
    /// Configuration rooted at an explicit directory (no environment lookup).
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: Some(dir.into()),
            ..Self::default()
        }
    }

    /// Builder-style override for the entry cap.
    pub fn max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Builder-style override for the decay half life in days.
    pub fn decay_half_life_days(mut self, days: f64) -> Self {
        self.decay_half_life_days = days;
        self
    }

    /// Builder-style override for the learning switch.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Builder-style override for the serialized file size limit.
    pub fn max_file_bytes(mut self, bytes: u64) -> Self {
        self.max_file_bytes = bytes;
        self
    }

    /// Validate configuration values.
    pub fn validate(&self) -> Result<(), HistoryError> {
        if !self.decay_half_life_days.is_finite() || self.decay_half_life_days <= 0.0 {
            return Err(HistoryError::InvalidConfig(format!(
                "decay_half_life_days must be finite and > 0 (got {})",
                self.decay_half_life_days
            )));
        }
        if self.max_file_bytes == 0 {
            return Err(HistoryError::InvalidConfig(
                "max_file_bytes must be > 0".to_string(),
            ));
        }
        Ok(())
    }

    /// Resolve the directory used for persistence.
    pub fn history_dir(&self) -> Result<PathBuf, HistoryError> {
        match &self.dir {
            Some(dir) => {
                if dir.as_os_str().is_empty() {
                    return Err(HistoryError::InvalidConfig(
                        "history dir must not be empty".to_string(),
                    ));
                }
                Ok(dir.clone())
            }
            None => default_history_dir(),
        }
    }

    /// Path of the JSONL history file for this configuration.
    pub fn history_file(&self) -> Result<PathBuf, HistoryError> {
        Ok(self.history_dir()?.join(HISTORY_FILE_NAME))
    }
}

/// File name used inside the history directory.
pub const HISTORY_FILE_NAME: &str = "history.jsonl";
/// Advisory cross-process lock file kept inside the history directory.
pub const HISTORY_LOCK_FILE_NAME: &str = ".history.lock";

/// Resolve `$XDG_DATA_HOME`, falling back to `$HOME/.local/share`.
pub fn xdg_data_home() -> Result<PathBuf, HistoryError> {
    if let Some(value) = std::env::var_os("XDG_DATA_HOME") {
        let path = PathBuf::from(value);
        if !path.as_os_str().is_empty() {
            return Ok(path);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if !home.as_os_str().is_empty() {
            return Ok(home.join(".local").join("share"));
        }
    }
    Err(HistoryError::NoDataHome)
}

/// `$XDG_DATA_HOME/glint-ime/history`.
pub fn default_history_dir() -> Result<PathBuf, HistoryError> {
    Ok(xdg_data_home()?.join("glint-ime").join("history"))
}

/// Why a commit was not recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Learning is switched off.
    Disabled,
    /// Protected/sensitive input such as a password field.
    Sensitive,
    /// Automatic completion or automatic commit must never be learned.
    AutomaticNotRecorded,
    /// Capacity is zero, so nothing may be stored.
    ZeroCapacity,
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            SkipReason::Disabled => "disabled",
            SkipReason::Sensitive => "sensitive",
            SkipReason::AutomaticNotRecorded => "automatic_not_recorded",
            SkipReason::ZeroCapacity => "zero_capacity",
        };
        f.write_str(s)
    }
}

/// How a candidate reached the commit point.
///
/// Only explicit user selections are recorded. Automatic completion and
/// automatic commit outcomes are rejected by the store even if a caller tries
/// to record them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitKind {
    /// The user explicitly selected/committed a normal candidate.
    ExplicitSelection,
    /// The user explicitly selected a typo-correction candidate.
    CorrectionExplicitSelection,
    /// The system automatically completed the input (never recorded).
    AutoCompletion,
    /// The system committed automatically (never recorded).
    AutoCommit,
}

impl CommitKind {
    /// True only for explicit user selections (normal or correction).
    pub fn is_explicit(self) -> bool {
        matches!(
            self,
            CommitKind::ExplicitSelection | CommitKind::CorrectionExplicitSelection
        )
    }

    /// True for automatic completion / automatic commit.
    pub fn is_automatic(self) -> bool {
        !self.is_explicit()
    }

    /// True when this commit records into the explicit correction history.
    pub fn is_correction(self) -> bool {
        matches!(self, CommitKind::CorrectionExplicitSelection)
    }
}

/// Result of a record attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RecordOutcome {
    /// The selection was recorded and persisted.
    Recorded {
        /// Total recorded count for this `(reading, surface)`.
        count: u64,
        /// Number of other entries evicted to respect `max_entries`.
        evicted: usize,
    },
    /// The selection was intentionally skipped without an error.
    Skipped(SkipReason),
}

/// Result of a non-blocking async record call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AsyncRecordStatus {
    /// Queued for the background writer.
    Enqueued,
    /// Not queued because the commit must not be recorded.
    Skipped(SkipReason),
    /// Queue was full; the record was dropped and a warning was raised.
    DroppedQueueFull,
}

/// Persisted history entry for one `(reading, surface)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub reading: String,
    pub surface: String,
    /// Total explicit selection count (normal + explicit correction selections).
    pub count: u64,
    /// Subset of `count` that came from explicit typo-correction selections.
    pub correction_count: u64,
    pub first_ms: u64,
    pub last_ms: u64,
    pub last_correction_ms: Option<u64>,
}

/// One ranked lookup result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredEntry {
    pub reading: String,
    pub surface: String,
    pub score: f64,
    pub count: u64,
    pub last_ms: u64,
}

/// Non-fatal diagnostics surfaced honestly to callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "warning", rename_all = "snake_case")]
pub enum HistoryWarning {
    CorruptFileQuarantined {
        path: String,
        quarantine_path: String,
        reason: String,
    },
    StorageLimitExceeded {
        needed_bytes: u64,
        limit_bytes: u64,
    },
    AsyncQueueFull,
    AsyncPersistFailed {
        message: String,
    },
}

/// Errors returned by the history store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    InvalidConfig(String),
    NoDataHome,
    InvalidInput(String),
    Io { path: String, message: String },
    Serialization(String),
    StorageLimitExceeded { needed_bytes: u64, limit_bytes: u64 },
    AsyncClosed,
    Internal(String),
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HistoryError::InvalidConfig(m) => write!(f, "invalid history config: {m}"),
            HistoryError::NoDataHome => {
                write!(f, "cannot resolve XDG_DATA_HOME or HOME")
            }
            HistoryError::InvalidInput(m) => write!(f, "invalid history input: {m}"),
            HistoryError::Io { path, message } => write!(f, "history io error at {path}: {message}"),
            HistoryError::Serialization(m) => write!(f, "history serialization error: {m}"),
            HistoryError::StorageLimitExceeded {
                needed_bytes,
                limit_bytes,
            } => write!(
                f,
                "history storage limit exceeded: need {needed_bytes} bytes, limit {limit_bytes} bytes"
            ),
            HistoryError::AsyncClosed => write!(f, "history async writer is closed"),
            HistoryError::Internal(m) => write!(f, "internal history error: {m}"),
        }
    }
}

impl std::error::Error for HistoryError {}

pub(crate) fn io_err(path: &Path, err: std::io::Error) -> HistoryError {
    HistoryError::Io {
        path: path.display().to_string(),
        message: err.to_string(),
    }
}

/// Validate a reading/surface pair before it enters the store.
pub(crate) fn validate_field(name: &str, value: &str) -> Result<(), HistoryError> {
    if value.is_empty() {
        return Err(HistoryError::InvalidInput(format!(
            "{name} must not be empty"
        )));
    }
    if value.chars().count() > MAX_FIELD_CHARS {
        return Err(HistoryError::InvalidInput(format!(
            "{name} exceeds {MAX_FIELD_CHARS} characters"
        )));
    }
    if value.contains('\0') {
        return Err(HistoryError::InvalidInput(format!(
            "{name} must not contain NUL"
        )));
    }
    Ok(())
}

/// Current wall-clock time in milliseconds since the Unix epoch.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) const MS_PER_DAY: f64 = 86_400_000.0;

/// Recency decay factor in `(0, 1]` for an entry last selected at `last_ms`.
pub fn decay_factor(last_ms: u64, now_ms: u64, half_life_days: f64) -> f64 {
    if !half_life_days.is_finite() || half_life_days <= 0.0 {
        return 0.0;
    }
    let age_ms = now_ms.saturating_sub(last_ms) as f64;
    let age_days = age_ms / MS_PER_DAY;
    0.5_f64.powf(age_days / half_life_days)
}

/// `score = frequency * recency_decay` with no extra layering.
pub fn compute_score(count: u64, last_ms: u64, now_ms: u64, half_life_days: f64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    count as f64 * decay_factor(last_ms, now_ms, half_life_days)
}

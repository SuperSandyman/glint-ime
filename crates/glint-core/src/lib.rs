//! glint-core — headless Rust IME core for Glint IME v0.1 (W1 vertical slice).
//!
//! Provides romaji-kana composition, the input state machine, generation /
//! deadline scheduling, conversion/dictionary/typo/history boundaries and a
//! non-blocking conversion worker session.

pub mod config;
pub mod conversion;
pub mod dictionary;
pub mod engine;
pub mod history;
pub mod romaji;
pub mod runtime;
pub mod scheduler;
pub mod session;
pub mod types;
pub mod typo;

pub use config::{Config, ConfigError};
pub use conversion::{ConversionAdapter, UnavailableAdapter};
pub use dictionary::{DictionaryEntry, DictionaryLookup, MiniDictionary};
pub use engine::{Engine, EngineKeyResult};
pub use history::{History, HistoryEntry};
pub use romaji::{Composer, parse_romaji};
pub use runtime::{AdapterOutcome, ConversionJob, ConversionResult, ConversionRuntime};
pub use scheduler::{JobMeta, Scheduler};
pub use session::Session;
pub use types::{
    Candidate, ConversionError, ConversionRequest, InputClass, KeyInput, Mode, RejectReason,
    EVENT_CANDIDATES, EVENT_COMMIT, EVENT_FALLBACK, EVENT_STALE_DISCARDED, MOD_ALT, MOD_CTRL,
    MOD_SHIFT, MOD_SUPER,
};
pub use typo::{
    HeuristicTypo, TypoDecision, TypoEngine, TypoResult, TypoSuggestion,
};

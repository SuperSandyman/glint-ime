//! Conversion backend adapter boundary.

use crate::types::{Candidate, ConversionError, ConversionRequest};

/// Pluggable conversion backend (Mitsume in W1, other models later).
///
/// Implementations must be `Send` because they run on the background worker
/// thread. They receive at most one request per reading and must never be
/// called from the Fcitx5 event-loop thread directly.
pub trait ConversionAdapter: Send {
    /// Human-readable backend name used in diagnostics and candidate sources.
    fn name(&self) -> &str;

    /// Convert `reading` with optional left context. Must return within the
    /// caller's deadline contract and never panic across the worker boundary.
    fn convert(&mut self, request: &ConversionRequest)
        -> Result<Vec<Candidate>, ConversionError>;

    /// Optional correction on the conversion worker, never on the input thread.
    fn correct(&self, _request: &ConversionRequest) -> Option<crate::typo::TypoResult> {
        None
    }

    fn convert_pending(&mut self, request: &ConversionRequest, work: &crate::runtime::Work)
        -> Result<Vec<Candidate>, ConversionError> {
        if work.live { self.convert_live(request) } else { self.convert(request) }
    }

    fn convert_live(&mut self, request: &ConversionRequest) -> Result<Vec<Candidate>, ConversionError> {
        self.convert(request)
    }
}

/// Adapter that always fails; useful as a placeholder for tests and explicit
/// fallback-only configurations.
pub struct UnavailableAdapter {
    reason: String,
}

impl UnavailableAdapter {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl ConversionAdapter for UnavailableAdapter {
    fn name(&self) -> &str {
        "unavailable"
    }

    fn convert(
        &mut self,
        _request: &ConversionRequest,
    ) -> Result<Vec<Candidate>, ConversionError> {
        Err(ConversionError::Unavailable(self.reason.clone()))
    }
}

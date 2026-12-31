//! glint-typo — Glint IME v0.1 W3: MEM-78 method B typo correction in Rust.
//!
//! Independent crate (no `glint-core` dependency). Public boundary:
//! input raw romaji + optional original reading/context/safety flags;
//! output three-tier `decision` (`KeepOriginal` / `PresentSuggestions` /
//! `PreferTopCandidate`), `original_reading`, ranked `candidates` with
//! confidence, and `model_id` / `model_sha256`.
//!
//! Default thresholds: `auto = 0.905`, `show = 0.40` (configurable).
//! High confidence never auto-commits: `PreferTopCandidate` only prefers the
//! top correction candidate for selection; the caller must wait for the user's
//! confirm/selection. Protected or sensitive input stops correction entirely.

#![allow(clippy::needless_range_loop)]

pub mod dictionary;
pub mod error;
pub mod features;
pub mod json;
pub mod lgbm;
pub mod romaji;
pub mod romaji_table;
pub mod search;
pub mod sha256;

use std::path::Path;

use dictionary::Dictionary;
use error::TypoError;
use features::{
    extract_candidate_features, round_features_to_f32, FEATURE_NAMES,
};
use lgbm::LgbmModel;
use romaji::{normalize_reading, parse_romaji};
use search::{prepare_b, b_rank_score, SearchConfig};

pub const MODEL_ID: &str = "mem78-b-lightgbm";
/// SHA-256 of frozen `model-b-lightgbm.txt` (MEM-78 B).
pub const MODEL_B_SHA256: &str = "6cda3ae877642131c7be8a71769d85efc57233082ddddb70414976206d943825";
pub const DEFAULT_AUTO_THRESHOLD: f64 = 0.905;
pub const DEFAULT_SHOW_THRESHOLD: f64 = 0.40;

#[derive(Clone, Debug, PartialEq)]
pub struct TypoConfig {
    pub auto_threshold: f64,
    pub show_threshold: f64,
    pub top_k: usize,
    /// When true (default), loading a model checks `MODEL_B_SHA256` unless an
    /// explicit expected hash was provided.
    pub verify_model_sha256: bool,
    pub expected_model_sha256: Option<String>,
    pub search: SearchConfig,
}

impl Default for TypoConfig {
    fn default() -> Self {
        TypoConfig {
            auto_threshold: DEFAULT_AUTO_THRESHOLD,
            show_threshold: DEFAULT_SHOW_THRESHOLD,
            top_k: 3,
            verify_model_sha256: true,
            expected_model_sha256: None,
            search: SearchConfig::default(),
        }
    }
}

impl TypoConfig {
    pub fn validate(&self) -> Result<(), TypoError> {
        if !self.auto_threshold.is_finite() || !self.show_threshold.is_finite() {
            return Err(TypoError::Config("thresholds must be finite".into()));
        }
        if self.show_threshold < 0.0
            || self.show_threshold > 1.0
            || self.auto_threshold < 0.0
            || self.auto_threshold > 1.0
        {
            return Err(TypoError::Config(
                "thresholds must be probabilities in [0, 1]".into(),
            ));
        }
        if self.show_threshold > self.auto_threshold {
            return Err(TypoError::Config(
                "show_threshold must not exceed auto_threshold".into(),
            ));
        }
        if self.top_k == 0 {
            return Err(TypoError::Config("top_k must be >= 1".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SafetyFlags {
    /// IME off/direct input/password field or other protected context.
    pub protected: bool,
    /// Sensitive input (password/credential): correction stops.
    pub sensitive: bool,
}

#[derive(Clone, Debug)]
pub struct TypoRequest<'a> {
    pub raw_romaji: &'a str,
    pub original_reading: Option<&'a str>,
    /// Reserved minimal context information; frozen B does not consume it.
    pub left_context: Option<&'a str>,
    pub safety: SafetyFlags,
}

impl<'a> TypoRequest<'a> {
    pub fn new(raw_romaji: &'a str) -> Self {
        TypoRequest {
            raw_romaji,
            original_reading: None,
            left_context: None,
            safety: SafetyFlags::default(),
        }
    }
    pub fn with_original_reading(mut self, reading: &'a str) -> Self {
        self.original_reading = Some(reading);
        self
    }
    pub fn with_left_context(mut self, context: &'a str) -> Self {
        self.left_context = Some(context);
        self
    }
    pub fn with_safety(mut self, safety: SafetyFlags) -> Self {
        self.safety = safety;
        self
    }
    pub fn protected(mut self) -> Self {
        self.safety.protected = true;
        self
    }
    pub fn sensitive(mut self) -> Self {
        self.safety.sensitive = true;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypoDecision {
    KeepOriginal,
    PresentSuggestions,
    PreferTopCandidate,
}

impl TypoDecision {
    pub fn as_str(&self) -> &'static str {
        match self {
            TypoDecision::KeepOriginal => "KeepOriginal",
            TypoDecision::PresentSuggestions => "PresentSuggestions",
            TypoDecision::PreferTopCandidate => "PreferTopCandidate",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TypoCandidate {
    pub reading: String,
    /// P(correct) from the frozen LightGBM model (candidate evaluation is
    /// separate from the adoption gate).
    pub confidence: f64,
    /// 1-based confidence rank among returned candidates.
    pub rank: usize,
    /// 1-based MEM-75 B-pool position (b_rank_score order, top-k).
    pub pool_rank: usize,
    pub romaji: String,
    pub edit_cost: f64,
    pub edit_kind: String,
    pub b_rank_score: f64,
    pub features: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypoReason {
    ProtectedInput,
    SensitiveInput,
    NoCandidates,
    BelowShowThreshold,
    /// Candidate evaluation succeeded; decision tier comes from the gate.
    GateEvaluated,
}

impl TypoReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            TypoReason::ProtectedInput => "protected_input",
            TypoReason::SensitiveInput => "sensitive_input",
            TypoReason::NoCandidates => "no_candidates",
            TypoReason::BelowShowThreshold => "below_show_threshold",
            TypoReason::GateEvaluated => "gate_evaluated",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TypoResult {
    pub decision: TypoDecision,
    pub original_reading: Option<String>,
    pub candidates: Vec<TypoCandidate>,
    pub model_id: String,
    pub model_sha256: String,
    pub original_romaji: String,
    pub reason: TypoReason,
    /// Always false: the typo module never commits input on its own.
    pub auto_committed: bool,
    /// True for every decision; a high-confidence candidate still requires the
    /// user's selection/commit.
    pub requires_user_confirmation: bool,
}

impl TypoResult {
    /// Preferred reading for UI ordering. `PreferTopCandidate` returns the top
    /// candidate reading, `PresentSuggestions`/`KeepOriginal` keep original.
    /// Never an auto-commit.
    pub fn preferred_reading(&self) -> Option<&str> {
        match self.decision {
            TypoDecision::PreferTopCandidate => {
                self.candidates.first().map(|c| c.reading.as_str())
            }
            _ => self.original_reading.as_deref(),
        }
    }
}

/// Candidate evaluation in MEM-75 B-pool order (used for parity/feature dumps
/// and internally by the adoption gate).
#[derive(Clone, Debug)]
pub struct PoolEvaluation {
    pub original_reading: Option<String>,
    pub exact_coverage: bool,
    pub segments: Vec<search::Segment>,
    pub total_candidate_count: usize,
    /// Top-k candidates in MEM-75 B-pool order (pool_rank 1..=k).
    pub candidates: Vec<TypoCandidate>,
}

impl PoolEvaluation {
    pub fn best_confidence(&self) -> f64 {
        self.candidates
            .iter()
            .map(|c| c.confidence)
            .fold(f64::NEG_INFINITY, f64::max)
    }
    /// Confidence-ordered candidate clone (ties keep pool order).
    pub fn candidates_by_confidence(&self) -> Vec<TypoCandidate> {
        let mut ordered = self.candidates.clone();
        ordered.sort_by(|a, b| {
            b.confidence
                .partial_cmp(&a.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.pool_rank.cmp(&b.pool_rank))
        });
        for (idx, cand) in ordered.iter_mut().enumerate() {
            cand.rank = idx + 1;
        }
        ordered
    }
}

pub struct TypoEngine {
    dictionary: Dictionary,
    model: LgbmModel,
    config: TypoConfig,
    model_sha256: String,
}

impl TypoEngine {
    pub fn from_json_text(
        dictionary_json: &str,
        model_text: &str,
        config: TypoConfig,
    ) -> Result<Self, TypoError> {
        config.validate()?;
        let dictionary = Dictionary::from_json_text(dictionary_json)?;
        let model = LgbmModel::parse(model_text)?;
        model.validate_feature_names(&FEATURE_NAMES)?;
        let actual_sha = sha256::sha256_hex(model_text.as_bytes());
        if config.verify_model_sha256 {
            let expected = config
                .expected_model_sha256
                .as_deref()
                .unwrap_or(MODEL_B_SHA256);
            if actual_sha != expected {
                return Err(TypoError::Model(format!(
                    "model sha256 mismatch: actual={actual_sha} expected={expected}"
                )));
            }
        }
        Ok(TypoEngine {
            dictionary,
            model,
            config,
            model_sha256: actual_sha,
        })
    }

    pub fn from_files(
        dictionary_path: &Path,
        model_path: &Path,
        config: TypoConfig,
    ) -> Result<Self, TypoError> {
        let dict_text = std::fs::read_to_string(dictionary_path)?;
        let model_text = std::fs::read_to_string(model_path)?;
        Self::from_json_text(&dict_text, &model_text, config)
    }

    pub fn model_id(&self) -> &str {
        MODEL_ID
    }
    pub fn model_sha256(&self) -> &str {
        &self.model_sha256
    }
    pub fn config(&self) -> &TypoConfig {
        &self.config
    }
    pub fn dictionary(&self) -> &Dictionary {
        &self.dictionary
    }
    pub fn model(&self) -> &LgbmModel {
        &self.model
    }

    pub fn analyze(&self, request: &TypoRequest<'_>) -> Result<TypoResult, TypoError> {
        let raw = request.raw_romaji;
        if request.safety.protected || request.safety.sensitive {
            let reason = if request.safety.sensitive {
                TypoReason::SensitiveInput
            } else {
                TypoReason::ProtectedInput
            };
            let original_reading = request
                .original_reading
                .map(|s| s.to_string())
                .or_else(|| {
                    let parsed = parse_romaji(raw);
                    if parsed.valid && !parsed.reading.is_empty() {
                        Some(normalize_reading(&parsed.reading))
                    } else {
                        None
                    }
                });
            return Ok(TypoResult {
                decision: TypoDecision::KeepOriginal,
                original_reading,
                candidates: Vec::new(),
                model_id: MODEL_ID.to_string(),
                model_sha256: self.model_sha256.clone(),
                original_romaji: raw.to_string(),
                reason,
                auto_committed: false,
                requires_user_confirmation: true,
            });
        }

        let evaluation = self.evaluate_candidates(raw, request.original_reading)?;
        let original_reading = evaluation.original_reading.clone();
        if evaluation.candidates.is_empty() {
            return Ok(TypoResult {
                decision: TypoDecision::KeepOriginal,
                original_reading,
                candidates: Vec::new(),
                model_id: MODEL_ID.to_string(),
                model_sha256: self.model_sha256.clone(),
                original_romaji: raw.to_string(),
                reason: TypoReason::NoCandidates,
                auto_committed: false,
                requires_user_confirmation: true,
            });
        }
        let ranked = evaluation.candidates_by_confidence();
        let best_conf = evaluation.best_confidence();
        if best_conf >= self.config.auto_threshold {
            Ok(TypoResult {
                decision: TypoDecision::PreferTopCandidate,
                original_reading,
                candidates: ranked,
                model_id: MODEL_ID.to_string(),
                model_sha256: self.model_sha256.clone(),
                original_romaji: raw.to_string(),
                reason: TypoReason::GateEvaluated,
                auto_committed: false,
                requires_user_confirmation: true,
            })
        } else if best_conf >= self.config.show_threshold {
            Ok(TypoResult {
                decision: TypoDecision::PresentSuggestions,
                original_reading,
                candidates: ranked,
                model_id: MODEL_ID.to_string(),
                model_sha256: self.model_sha256.clone(),
                original_romaji: raw.to_string(),
                reason: TypoReason::GateEvaluated,
                auto_committed: false,
                requires_user_confirmation: true,
            })
        } else {
            Ok(TypoResult {
                decision: TypoDecision::KeepOriginal,
                original_reading,
                candidates: Vec::new(), // low confidence: do not present corrections
                model_id: MODEL_ID.to_string(),
                model_sha256: self.model_sha256.clone(),
                original_romaji: raw.to_string(),
                reason: TypoReason::BelowShowThreshold,
                auto_committed: false,
                requires_user_confirmation: true,
            })
        }
    }

    /// Evaluate candidate pool + 52 features + model probabilities without
    /// applying the presentation/adoption gate. Used by parity tests and eval.
    pub fn evaluate_candidates(
        &self,
        raw: &str,
        original_override: Option<&str>,
    ) -> Result<PoolEvaluation, TypoError> {
        let mut search_config = self.config.search.clone();
        search_config.top_k = self.config.top_k;
        let prepared = prepare_b(raw, &self.dictionary, original_override, &search_config);
        let original_reading = prepared.original_reading.clone();
        let mut raw_candidates: Vec<TypoCandidate> = Vec::new();
        for (idx, candidate) in prepared.top_corrections.iter().enumerate() {
            let position = idx + 1;
            let features = extract_candidate_features(
                raw,
                &prepared,
                candidate,
                &self.dictionary,
                &search_config.ranking,
                position,
            );
            let rounded = round_features_to_f32(&features);
            let confidence = self.model.predict_probability(&rounded)?;
            raw_candidates.push(TypoCandidate {
                reading: candidate.reading.clone().unwrap_or_default(),
                confidence,
                rank: 0,
                pool_rank: position,
                romaji: candidate.romaji.clone(),
                edit_cost: candidate.edit_cost,
                edit_kind: candidate.edit_kind.clone(),
                b_rank_score: b_rank_score(candidate, &search_config.ranking),
                features,
            });
        }
        Ok(PoolEvaluation {
            original_reading,
            exact_coverage: prepared.exact_coverage,
            segments: prepared.segments,
            total_candidate_count: prepared.total_candidate_count,
            candidates: raw_candidates,
        })
    }
}

/// Convenience helper for integration callers that only have raw romaji.
pub fn analyze_raw(engine: &TypoEngine, raw_romaji: &str) -> Result<TypoResult, TypoError> {
    engine.analyze(&TypoRequest::new(raw_romaji))
}

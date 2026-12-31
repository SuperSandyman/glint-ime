//! Separate ranking axes.
//!
//! Glint keeps Mozc-style dictionary cost and neural model scores as distinct
//! types. There is deliberately no conversion, `From`, or arithmetic between
//! them: a model score must never be written into an entry's `cost` field, and
//! dictionary cost must never be interpreted as a model probability.

use serde::{Deserialize, Serialize};

/// Dictionary cost (smaller is better), e.g. Mozc word cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DictionaryCost(pub i32);

/// Model score (higher is better in the model's own scale, e.g. logit/log-prob).
/// This type is intentionally not `Ord` against `DictionaryCost`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ModelScore(pub f64);

/// Optional per-candidate axes kept separately. History adjustment is a third
/// separate slot, also not mixed into `dict_cost` or `model_score`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CandidateAxes {
    pub dict_cost: DictionaryCost,
    pub model_score: Option<ModelScore>,
    pub history_adjustment: Option<f64>,
}

impl CandidateAxes {
    pub fn new(dict_cost: i32) -> Self {
        Self {
            dict_cost: DictionaryCost(dict_cost),
            model_score: None,
            history_adjustment: None,
        }
    }

    pub fn with_model_score(mut self, score: f64) -> Self {
        self.model_score = Some(ModelScore(score));
        self
    }

    pub fn with_history_adjustment(mut self, adjustment: f64) -> Self {
        self.history_adjustment = Some(adjustment);
        self
    }
}

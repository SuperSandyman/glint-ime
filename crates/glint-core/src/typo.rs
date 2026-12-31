//! Typo-correction hook.
//!
//! W1 provides the stable decision interface and a minimal trailing-`x`
//! heuristic so the safety policy (low/mid/high confidence, never auto-commit)
//! can be exercised. W3 will replace the heuristic with the full MEM-78 B
//! LightGBM port through this same trait.

use crate::romaji::parse_romaji;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypoDecision {
    KeepOriginal,
    PresentSuggestions,
    PreferTopCandidate,
}

impl TypoDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            TypoDecision::KeepOriginal => "keep-original",
            TypoDecision::PresentSuggestions => "present-suggestions",
            TypoDecision::PreferTopCandidate => "prefer-top-candidate",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypoSuggestion {
    pub reading: String,
    pub confidence: f64,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypoResult {
    pub decision: TypoDecision,
    pub original_reading: String,
    pub suggestions: Vec<TypoSuggestion>,
    pub model_id: String,
}

impl TypoResult {
    pub fn keep(original_reading: &str, model_id: &str) -> Self {
        Self {
            decision: TypoDecision::KeepOriginal,
            original_reading: original_reading.to_string(),
            suggestions: Vec::new(),
            model_id: model_id.to_string(),
        }
    }
}

pub trait TypoEngine: Send {
    fn suggest(&self, raw: &str, original_reading: &str) -> TypoResult;

    /// Update configured thresholds after a settings reload.
    fn configure(&mut self, _auto_threshold: f64, _show_threshold: f64) {}
}

/// Minimal W1 heuristic. It only corrects a dangling trailing `x` when the
/// remainder is valid romaji; real typo correction is delegated to W3.
#[derive(Clone, Debug)]
pub struct HeuristicTypo {
    pub auto_threshold: f64,
    pub show_threshold: f64,
}

impl Default for HeuristicTypo {
    fn default() -> Self {
        Self {
            auto_threshold: 0.905,
            show_threshold: 0.40,
        }
    }
}

impl HeuristicTypo {
    pub fn new(auto_threshold: f64, show_threshold: f64) -> Self {
        let auto = auto_threshold.clamp(0.0, 1.0);
        let show = show_threshold.clamp(0.0, auto);
        Self {
            auto_threshold: auto,
            show_threshold: show,
        }
    }

    fn decide(&self, confidence: f64) -> TypoDecision {
        if confidence >= self.auto_threshold {
            TypoDecision::PreferTopCandidate
        } else if confidence >= self.show_threshold {
            TypoDecision::PresentSuggestions
        } else {
            TypoDecision::KeepOriginal
        }
    }
}

impl TypoEngine for HeuristicTypo {
    fn configure(&mut self, auto_threshold: f64, show_threshold: f64) {
        *self = HeuristicTypo::new(auto_threshold, show_threshold);
    }

    fn suggest(&self, raw: &str, original_reading: &str) -> TypoResult {
        let mut result = TypoResult::keep(original_reading, "glint-typo-w1-heuristic");
        if raw.len() >= 2 && raw.ends_with('x') {
            let base = &raw[..raw.len() - 1];
            let mut corrected: Option<String> = None;
            let parsed = parse_romaji(base);
            if parsed.valid && !parsed.reading.is_empty() && parsed.reading != original_reading {
                corrected = Some(parsed.reading);
            } else if base.ends_with(|c: char| {
                matches!(c, 'b' | 'c' | 'd' | 'f' | 'g' | 'h' | 'j' | 'k' | 'l' | 'm' | 'p' | 'q' | 'r' | 's' | 't' | 'v' | 'w' | 'x' | 'y' | 'z')
            }) {
                // A dangling consonant followed by an accidental x: try the
                // common ん (n) correction for the final consonant.
                let mut with_n = base[..base.len() - 1].to_string();
                with_n.push('n');
                let alt = parse_romaji(&with_n);
                if alt.valid && !alt.reading.is_empty() && alt.reading != original_reading {
                    corrected = Some(alt.reading);
                }
            }
            if let Some(reading) = corrected {
                let confidence = 0.93;
                let decision = self.decide(confidence);
                result.decision = decision;
                if decision != TypoDecision::KeepOriginal {
                    result.suggestions.push(TypoSuggestion {
                        reading,
                        confidence,
                        reason: "trailing-x".to_string(),
                    });
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_x_high_confidence_prefers_candidate_but_does_not_commit() {
        let typo = HeuristicTypo::default();
        let raw = "henkamx";
        let original = "へんか";
        let r = typo.suggest(raw, original);
        assert_eq!(r.decision, TypoDecision::PreferTopCandidate);
        assert_eq!(r.suggestions.len(), 1);
        assert_eq!(r.suggestions[0].reading, "へんかん");
    }

    #[test]
    fn unrelated_input_keeps_original() {
        let typo = HeuristicTypo::default();
        let r = typo.suggest("kyou", "きょう");
        assert_eq!(r.decision, TypoDecision::KeepOriginal);
        assert!(r.suggestions.is_empty());
    }

    #[test]
    fn thresholds_classify_medium() {
        let t = HeuristicTypo::new(0.905, 0.4);
        assert_eq!(t.decide(0.39), TypoDecision::KeepOriginal);
        assert_eq!(t.decide(0.40), TypoDecision::PresentSuggestions);
        assert_eq!(t.decide(0.904), TypoDecision::PresentSuggestions);
        assert_eq!(t.decide(0.905), TypoDecision::PreferTopCandidate);
    }
}

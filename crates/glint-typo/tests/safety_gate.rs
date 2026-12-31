//! Safety gate and model verification tests using the small synthetic fixtures
//! under `tests/fixtures/typo/` (no artifacts dependency).

use std::path::PathBuf;

use glint_typo::error::TypoError;
use glint_typo::sha256::sha256_hex;
use glint_typo::{
    TypoConfig, TypoDecision, TypoEngine, TypoReason, TypoRequest, DEFAULT_AUTO_THRESHOLD,
    DEFAULT_SHOW_THRESHOLD, MODEL_B_SHA256, MODEL_ID,
};

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/typo")
        .join(name)
}

fn fixture_text(name: &str) -> String {
    let path = fixture_path(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn config_for(model_text: &str) -> TypoConfig {
    TypoConfig {
        expected_model_sha256: Some(sha256_hex(model_text.as_bytes())),
        ..TypoConfig::default()
    }
}

fn engine_with_model(model_name: &str) -> (TypoEngine, String) {
    let dict_text = fixture_text("mini-dictionary.json");
    let model_text = fixture_text(model_name);
    let expected = sha256_hex(model_text.as_bytes());
    let engine = TypoEngine::from_json_text(
        &dict_text,
        &model_text,
        config_for(&model_text),
    )
    .expect("synthetic engine should load with matching expected sha");
    (engine, expected)
}

#[test]
fn default_thresholds_match_contract() {
    assert_eq!(DEFAULT_AUTO_THRESHOLD, 0.905);
    assert_eq!(DEFAULT_SHOW_THRESHOLD, 0.40);
    let cfg = TypoConfig::default();
    assert_eq!(cfg.auto_threshold, 0.905);
    assert_eq!(cfg.show_threshold, 0.40);
    assert!(cfg.verify_model_sha256);
    cfg.validate().expect("default config valid");

    // Misordered or out-of-range thresholds are rejected.
    let mut bad = TypoConfig::default();
    bad.show_threshold = 0.95;
    bad.auto_threshold = 0.90;
    assert!(matches!(bad.validate(), Err(TypoError::Config(_))));
    let mut bad = TypoConfig::default();
    bad.auto_threshold = f64::NAN;
    assert!(matches!(bad.validate(), Err(TypoError::Config(_))));
    let mut bad = TypoConfig::default();
    bad.top_k = 0;
    assert!(matches!(bad.validate(), Err(TypoError::Config(_))));
}

#[test]
fn three_tier_gate_prefers_never_auto_commits() {
    let req = TypoRequest::new("kaki");

    // High confidence (synthetic probability 0.95) -> PreferTopCandidate.
    let (high, high_sha) = engine_with_model("model-mini-high.txt");
    assert_eq!(high.model_id(), MODEL_ID);
    assert_eq!(high.model_sha256(), high_sha);
    let res = high.analyze(&req).expect("high analyze");
    assert_eq!(res.decision, TypoDecision::PreferTopCandidate);
    assert_eq!(res.decision.as_str(), "PreferTopCandidate");
    assert_eq!(res.reason, TypoReason::GateEvaluated);
    assert_eq!(res.original_reading.as_deref(), Some("かき"));
    assert_eq!(res.original_romaji, "kaki");
    assert_eq!(res.model_id, MODEL_ID);
    assert_eq!(res.model_sha256, high_sha);
    assert!(!res.auto_committed);
    assert!(res.requires_user_confirmation);
    assert!(!res.candidates.is_empty());
    let top = &res.candidates[0];
    assert_eq!(top.rank, 1);
    assert_eq!(top.reading, "かっき");
    assert!((top.confidence - 0.95).abs() < 1e-6);
    assert_eq!(res.preferred_reading(), Some("かっき"));
    // Even the preferred tier is only a suggestion for user confirmation.
    assert!(!res.auto_committed);

    // Mid confidence (synthetic probability 0.60) -> PresentSuggestions, but
    // the original reading is preserved as the preferred/UI base value.
    let (mid, _) = engine_with_model("model-mini-mid.txt");
    let res = mid.analyze(&req).expect("mid analyze");
    assert_eq!(res.decision, TypoDecision::PresentSuggestions);
    assert_eq!(res.reason, TypoReason::GateEvaluated);
    assert_eq!(res.original_reading.as_deref(), Some("かき"));
    assert_eq!(res.original_romaji, "kaki");
    assert!(!res.candidates.is_empty());
    assert!((res.candidates[0].confidence - 0.60).abs() < 1e-6);
    assert_eq!(res.preferred_reading(), Some("かき"));
    assert!(!res.auto_committed);
    assert!(res.requires_user_confirmation);

    // Low confidence (synthetic probability 0.10) -> KeepOriginal and no
    // correction candidates are presented.
    let (low, _) = engine_with_model("model-mini-low.txt");
    let res = low.analyze(&req).expect("low analyze");
    assert_eq!(res.decision, TypoDecision::KeepOriginal);
    assert_eq!(res.reason, TypoReason::BelowShowThreshold);
    assert_eq!(res.original_reading.as_deref(), Some("かき"));
    assert_eq!(res.original_romaji, "kaki");
    assert!(res.candidates.is_empty());
    assert_eq!(res.preferred_reading(), Some("かき"));
    assert!(!res.auto_committed);
    assert!(res.requires_user_confirmation);
}

#[test]
fn protected_and_sensitive_inputs_stop_correction() {
    let (high, _) = engine_with_model("model-mini-high.txt");

    let res = high
        .analyze(&TypoRequest::new("kaki").protected())
        .expect("protected analyze");
    assert_eq!(res.decision, TypoDecision::KeepOriginal);
    assert!(res.candidates.is_empty());
    assert_eq!(res.reason, TypoReason::ProtectedInput);
    assert_eq!(res.original_reading.as_deref(), Some("かき"));
    assert_eq!(res.original_romaji, "kaki");
    assert_eq!(res.preferred_reading(), Some("かき"));
    assert!(!res.auto_committed);
    assert!(res.requires_user_confirmation);

    let res = high
        .analyze(
            &TypoRequest::new("kaki")
                .with_original_reading("かき")
                .sensitive(),
        )
        .expect("sensitive analyze");
    assert_eq!(res.decision, TypoDecision::KeepOriginal);
    assert!(res.candidates.is_empty());
    assert_eq!(res.reason, TypoReason::SensitiveInput);
    assert_eq!(res.original_reading.as_deref(), Some("かき"));
    assert_eq!(res.preferred_reading(), Some("かき"));
    assert!(!res.auto_committed);
    assert!(res.requires_user_confirmation);

    // Both flags set: sensitive reason wins, still no correction.
    let res = high
        .analyze(
            &TypoRequest::new("kaki")
                .with_safety(glint_typo::SafetyFlags {
                    protected: true,
                    sensitive: true,
                }),
        )
        .expect("both flags analyze");
    assert_eq!(res.decision, TypoDecision::KeepOriginal);
    assert!(res.candidates.is_empty());
    assert_eq!(res.reason, TypoReason::SensitiveInput);
    assert_eq!(res.original_romaji, "kaki");
    assert!(!res.auto_committed);
}

#[test]
fn no_candidate_input_keeps_original() {
    let (high, _) = engine_with_model("model-mini-high.txt");
    let res = high
        .analyze(&TypoRequest::new("zzzz"))
        .expect("no-candidate analyze");
    assert_eq!(res.decision, TypoDecision::KeepOriginal);
    assert_eq!(res.reason, TypoReason::NoCandidates);
    assert!(res.candidates.is_empty());
    assert_eq!(res.original_romaji, "zzzz");
    assert!(!res.auto_committed);
    assert!(res.requires_user_confirmation);
    assert_eq!(res.preferred_reading(), res.original_reading.as_deref());
}

#[test]
fn model_sha256_verification() {
    let dict_text = fixture_text("mini-dictionary.json");
    let model_text = fixture_text("model-mini-high.txt");
    let actual_sha = sha256_hex(model_text.as_bytes());
    // Sanity: the pinned contract hash is the real frozen MEM-78 B model, not
    // this synthetic one, and the constant itself is the documented value.
    assert_eq!(
        MODEL_B_SHA256,
        "6cda3ae877642131c7be8a71769d85efc57233082ddddb70414976206d943825"
    );
    assert_ne!(actual_sha, MODEL_B_SHA256);

    // Default verification rejects a model that doesn't match the pinned hash.
    let err = match TypoEngine::from_json_text(&dict_text, &model_text, TypoConfig::default()) {
        Ok(_) => panic!("default pinned hash must reject synthetic model"),
        Err(err) => err,
    };
    match err {
        TypoError::Model(msg) => assert!(msg.contains("sha256 mismatch"), "msg={msg}"),
        other => panic!("expected Model error, got {other:?}"),
    }

    // Explicit expected hash (e.g. a validated deployment artifact) succeeds.
    let ok = TypoEngine::from_json_text(
        &dict_text,
        &model_text,
        TypoConfig {
            expected_model_sha256: Some(actual_sha.clone()),
            ..TypoConfig::default()
        },
    )
    .expect("matching expected sha should load");
    assert_eq!(ok.model_sha256(), actual_sha);

    // Wrong expected hash fails.
    let err = match TypoEngine::from_json_text(
        &dict_text,
        &model_text,
        TypoConfig {
            expected_model_sha256: Some("0".repeat(64)),
            ..TypoConfig::default()
        },
    ) {
        Ok(_) => panic!("wrong expected sha must fail"),
        Err(err) => err,
    };
    assert!(matches!(err, TypoError::Model(_)));

    // Verification can be explicitly disabled, but the actual hash is still
    // reported in results.
    let unverified = TypoEngine::from_json_text(
        &dict_text,
        &model_text,
        TypoConfig {
            verify_model_sha256: false,
            ..TypoConfig::default()
        },
    )
    .expect("verify_model_sha256=false should load");
    assert_eq!(unverified.model_sha256(), actual_sha);
}

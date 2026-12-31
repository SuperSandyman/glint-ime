//! Diagnostic tool for inspecting typo suggestions and feature matrices.

use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;

use glint_typo::features::FEATURE_NAMES;
use glint_typo::{TypoConfig, TypoDecision, TypoEngine, TypoEngine as _Engine, TypoRequest};

fn main() {
    if let Err(err) = run() {
        eprintln!("glint-typo-check: {err}");
        std::process::exit(1);
    }
}

fn usage() -> String {
    "usage: glint-typo-check dump --dict <json> --model <txt> --inputs <tsv> --out <tsv> [--limit N] [--auto F] [--show F]\n       glint-typo-check analyze --dict <json> --model <txt> --input <raw> [--auto F] [--show F] [--protected] [--sensitive] [--original-reading <kana>]".to_string()
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        return Err(usage());
    }
    let mode = args[0].as_str();
    let dict = PathBuf::from(arg_value(&args, "--dict").ok_or_else(|| usage())?);
    let model = PathBuf::from(arg_value(&args, "--model").ok_or_else(|| usage())?);
    let mut config = TypoConfig::default();
    if let Some(v) = arg_value(&args, "--auto") {
        config.auto_threshold = v.parse().map_err(|_| "bad --auto".to_string())?;
    }
    if let Some(v) = arg_value(&args, "--show") {
        config.show_threshold = v.parse().map_err(|_| "bad --show".to_string())?;
    }
    let engine = TypoEngine::from_files(&dict, &model, config)
        .map_err(|e| e.to_string())?;
    match mode {
        "dump" => dump(&engine, &args),
        "analyze" => analyze(&engine, &args),
        other => Err(format!("unknown mode '{other}'\n{}", usage())),
    }
}

fn dump(engine: &TypoEngine, args: &[String]) -> Result<(), String> {
    let inputs = PathBuf::from(arg_value(args, "--inputs").ok_or_else(|| usage())?);
    let out = PathBuf::from(arg_value(args, "--out").ok_or_else(|| usage())?);
    let limit: Option<usize> = arg_value(args, "--limit").and_then(|v| v.parse().ok());
    let reader: Box<dyn BufRead> = Box::new(BufReader::new(
        File::open(&inputs).map_err(|e| format!("open {}: {e}", inputs.display()))?,
    ));
    let mut writer = BufWriter::new(
        File::create(&out).map_err(|e| format!("create {}: {e}", out.display()))?,
    );
    let mut header = vec![
        "row_id".to_string(),
        "input".to_string(),
        "decision".to_string(),
        "original_reading".to_string(),
        "exact_coverage".to_string(),
        "total_candidates".to_string(),
        "pool_rank".to_string(),
        "conf_rank".to_string(),
        "reading".to_string(),
        "romaji".to_string(),
        "confidence".to_string(),
        "edit_cost".to_string(),
        "edit_kind".to_string(),
        "b_rank_score".to_string(),
    ];
    header.extend(FEATURE_NAMES.iter().map(|s| s.to_string()));
    writeln!(writer, "{}", header.join("\t")).map_err(|e| e.to_string())?;
    let mut count = 0usize;
    for line_result in reader.lines() {
        let line = line_result.map_err(|e| e.to_string())?;
        if line.trim().is_empty() || line.starts_with("id\t") {
            continue;
        }
        if let Some(lim) = limit {
            if count >= lim {
                break;
            }
        }
        let (row_id, raw) = match line.split_once('\t') {
            Some((id, raw)) => (id.to_string(), raw.to_string()),
            None => (format!("row{}", count), line.clone()),
        };
        let eval = engine
            .evaluate_candidates(&raw, None)
            .map_err(|e| e.to_string())?;
        let best = eval.best_confidence();
        let decision = if eval.candidates.is_empty() {
            TypoDecision::KeepOriginal
        } else if best >= engine.config().auto_threshold {
            TypoDecision::PreferTopCandidate
        } else if best >= engine.config().show_threshold {
            TypoDecision::PresentSuggestions
        } else {
            TypoDecision::KeepOriginal
        };
        let orig = eval.original_reading.clone().unwrap_or_default();
        let exact = if eval.exact_coverage { "1" } else { "0" };
        if eval.candidates.is_empty() {
            let base = vec![
                row_id.clone(),
                raw.clone(),
                decision.as_str().to_string(),
                orig.clone(),
                exact.to_string(),
                eval.total_candidate_count.to_string(),
                "0".to_string(),
                "0".to_string(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ];
            let mut fields = base;
            fields.extend((0..FEATURE_NAMES.len()).map(|_| String::new()));
            writeln!(writer, "{}", fields.join("\t")).map_err(|e| e.to_string())?;
        } else {
            let by_conf = eval.candidates_by_confidence();
            for cand in &eval.candidates {
                let conf_rank = by_conf
                    .iter()
                    .find(|c| c.pool_rank == cand.pool_rank)
                    .map(|c| c.rank)
                    .unwrap_or(0);
                let features: Vec<String> = cand
                    .features
                    .iter()
                    .map(|v| {
                        if v.is_nan() {
                            "nan".to_string()
                        } else {
                            format!("{:.17e}", v)
                        }
                    })
                    .collect();
                let mut fields = vec![
                    row_id.clone(),
                    raw.clone(),
                    decision.as_str().to_string(),
                    orig.clone(),
                    exact.to_string(),
                    eval.total_candidate_count.to_string(),
                    cand.pool_rank.to_string(),
                    conf_rank.to_string(),
                    cand.reading.clone(),
                    cand.romaji.clone(),
                    format!("{:.17e}", cand.confidence),
                    format!("{:.17e}", cand.edit_cost),
                    cand.edit_kind.clone(),
                    format!("{:.17e}", cand.b_rank_score),
                ];
                fields.extend(features);
                writeln!(writer, "{}", fields.join("\t")).map_err(|e| e.to_string())?;
            }
        }
        count += 1;
    }
    writer.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn analyze(engine: &TypoEngine, args: &[String]) -> Result<(), String> {
    let input = arg_value(args, "--input").ok_or_else(|| usage())?;
    let original = arg_value(args, "--original-reading");
    let mut req = TypoRequest::new(&input);
    if let Some(ref r) = original {
        req = req.with_original_reading(r);
    }
    if has_flag(args, "--protected") {
        req = req.protected();
    }
    if has_flag(args, "--sensitive") {
        req = req.sensitive();
    }
    let res = engine.analyze(&req).map_err(|e| e.to_string())?;
    println!("decision={}", res.decision.as_str());
    println!("original_reading={}", res.original_reading.clone().unwrap_or_default());
    println!("model_id={}", res.model_id);
    println!("model_sha256={}", res.model_sha256);
    println!("reason={}", res.reason.as_str());
    println!("auto_committed={}", res.auto_committed);
    println!("candidates={}", res.candidates.len());
    for c in &res.candidates {
        println!(
            "candidate\trank={}\tpool_rank={}\treading={}\tromaji={}\tconfidence={:.12}\tedit_kind={}",
            c.rank, c.pool_rank, c.reading, c.romaji, c.confidence, c.edit_kind
        );
    }
    let _ = _Engine::model_id(engine);
    Ok(())
}

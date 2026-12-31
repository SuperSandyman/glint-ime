//! Pure-Rust LightGBM text-model parser and tree evaluator (no C dependency).
//!
//! Supports the frozen model format (`tree`, `version=v4`, binary objective with
//! sigmoid, numerical splits, `Tree=N` blocks with
//! split_feature/threshold/decision_type/left_child/right_child/leaf_value).

use std::collections::HashMap;

use crate::error::TypoError;

#[derive(Clone, Debug)]
pub struct Tree {
    pub num_leaves: usize,
    pub split_feature: Vec<i64>,
    pub threshold: Vec<f64>,
    pub decision_type: Vec<u8>,
    pub left_child: Vec<i64>,
    pub right_child: Vec<i64>,
    pub leaf_value: Vec<f64>,
}

#[derive(Clone, Debug)]
pub struct LgbmModel {
    pub feature_names: Vec<String>,
    pub max_feature_idx: usize,
    pub objective: String,
    pub sigmoid: f64,
    pub trees: Vec<Tree>,
}

fn parse_f64_list(value: &str, what: &str, tree: usize) -> Result<Vec<f64>, TypoError> {
    value
        .split_whitespace()
        .map(|tok| {
            tok.parse::<f64>()
                .map_err(|_| TypoError::Model(format!("tree {tree}: bad {what} '{tok}'")))
        })
        .collect()
}

fn parse_i64_list(value: &str, what: &str, tree: usize) -> Result<Vec<i64>, TypoError> {
    value
        .split_whitespace()
        .map(|tok| {
            tok.parse::<i64>()
                .map_err(|_| TypoError::Model(format!("tree {tree}: bad {what} '{tok}'")))
        })
        .collect()
}

fn parse_u8_list(value: &str, what: &str, tree: usize) -> Result<Vec<u8>, TypoError> {
    value
        .split_whitespace()
        .map(|tok| {
            tok.parse::<u8>()
                .map_err(|_| TypoError::Model(format!("tree {tree}: bad {what} '{tok}'")))
        })
        .collect()
}

fn finish_tree(
    index: usize,
    fields: &HashMap<String, String>,
) -> Result<Tree, TypoError> {
    let get = |key: &str| -> Result<&str, TypoError> {
        fields
            .get(key)
            .map(|s| s.as_str())
            .ok_or_else(|| TypoError::Model(format!("tree {index}: missing {key}")))
    };
    let num_leaves: usize = get("num_leaves")?
        .parse()
        .map_err(|_| TypoError::Model(format!("tree {index}: bad num_leaves")))?;
    let split_feature = parse_i64_list(get("split_feature")?, "split_feature", index)?;
    let threshold = parse_f64_list(get("threshold")?, "threshold", index)?;
    let decision_type = parse_u8_list(get("decision_type")?, "decision_type", index)?;
    let left_child = parse_i64_list(get("left_child")?, "left_child", index)?;
    let right_child = parse_i64_list(get("right_child")?, "right_child", index)?;
    let leaf_value = parse_f64_list(get("leaf_value")?, "leaf_value", index)?;
    let internal = num_leaves.saturating_sub(1);
    if split_feature.len() != internal
        || threshold.len() != internal
        || decision_type.len() != internal
        || left_child.len() != internal
        || right_child.len() != internal
        || leaf_value.len() != num_leaves
    {
        return Err(TypoError::Model(format!(
            "tree {index}: array size mismatch leaves={num_leaves} split={} threshold={} decision={} left={} right={} leaf={}",
            split_feature.len(),
            threshold.len(),
            decision_type.len(),
            left_child.len(),
            right_child.len(),
            leaf_value.len()
        )));
    }
    Ok(Tree {
        num_leaves,
        split_feature,
        threshold,
        decision_type,
        left_child,
        right_child,
        leaf_value,
    })
}

impl LgbmModel {
    pub fn parse(text: &str) -> Result<Self, TypoError> {
        let mut feature_names: Vec<String> = Vec::new();
        let mut max_feature_idx = 0usize;
        let mut objective = String::new();
        let mut sigmoid = 1.0f64;
        let mut trees: Vec<Tree> = Vec::new();
        let mut current: Option<(usize, HashMap<String, String>)> = None;
        for raw_line in text.lines() {
            let line = raw_line.trim_end();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("Tree=") {
                if let Some((idx, fields)) = current.take() {
                    trees.push(finish_tree(idx, &fields)?);
                }
                let idx: usize = rest
                    .trim()
                    .parse()
                    .map_err(|_| TypoError::Model(format!("bad Tree index '{rest}'")))?;
                current = Some((idx, HashMap::new()));
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if let Some((_, fields)) = current.as_mut() {
                if matches!(
                    key,
                    "num_leaves"
                        | "split_feature"
                        | "threshold"
                        | "decision_type"
                        | "left_child"
                        | "right_child"
                        | "leaf_value"
                ) {
                    fields.insert(key.to_string(), value.trim().to_string());
                }
                continue;
            }
            match key {
                "max_feature_idx" => {
                    max_feature_idx = value
                        .trim()
                        .parse()
                        .map_err(|_| TypoError::Model(format!("bad max_feature_idx '{value}'")))?;
                }
                "feature_names" => {
                    feature_names = value.split_whitespace().map(|s| s.to_string()).collect();
                }
                "objective" => {
                    objective = value.trim().to_string();
                    if let Some(idx) = objective.find("sigmoid:") {
                        let alpha = &objective[idx + "sigmoid:".len()..];
                        sigmoid = alpha
                            .split_whitespace()
                            .next()
                            .unwrap_or("1")
                            .parse()
                            .map_err(|_| TypoError::Model(format!("bad sigmoid '{alpha}'")))?;
                    }
                }
                _ => {}
            }
        }
        if let Some((idx, fields)) = current.take() {
            trees.push(finish_tree(idx, &fields)?);
        }
        if feature_names.is_empty() {
            return Err(TypoError::Model("model has no feature_names".into()));
        }
        if trees.is_empty() {
            return Err(TypoError::Model("model has no trees".into()));
        }
        if max_feature_idx + 1 != feature_names.len() {
            return Err(TypoError::Model(format!(
                "max_feature_idx={max_feature_idx} but feature_names={}",
                feature_names.len()
            )));
        }
        for (idx, tree) in trees.iter().enumerate() {
            for &feat in &tree.split_feature {
                if feat < 0 || feat as usize >= feature_names.len() {
                    return Err(TypoError::Model(format!(
                        "tree {idx}: split feature {feat} out of range"
                    )));
                }
            }
        }
        Ok(LgbmModel {
            feature_names,
            max_feature_idx,
            objective,
            sigmoid,
            trees,
        })
    }

    pub fn validate_feature_names(&self, expected: &[&str]) -> Result<(), TypoError> {
        if self.feature_names.len() != expected.len() {
            return Err(TypoError::Model(format!(
                "model expects {} features, expected {}",
                self.feature_names.len(),
                expected.len()
            )));
        }
        for (i, (got, want)) in self.feature_names.iter().zip(expected.iter()).enumerate() {
            if got != want {
                return Err(TypoError::Model(format!(
                    "feature name mismatch at {i}: model='{got}' expected='{want}'"
                )));
            }
        }
        Ok(())
    }

    pub fn predict_raw(&self, features: &[f64]) -> Result<f64, TypoError> {
        if features.len() != self.feature_names.len() {
            return Err(TypoError::Feature(format!(
                "expected {} features, got {}",
                self.feature_names.len(),
                features.len()
            )));
        }
        let mut total = 0.0f64;
        for (t_idx, tree) in self.trees.iter().enumerate() {
            let mut node = 0usize;
            loop {
                if node >= tree.split_feature.len() {
                    return Err(TypoError::Model(format!(
                        "tree {t_idx}: internal node {node} out of range"
                    )));
                }
                let feature_idx = tree.split_feature[node] as usize;
                let value = features[feature_idx];
                let decision = tree.decision_type[node];
                let left = if value.is_nan() {
                    (decision & 2) != 0
                } else if (decision & 1) != 0 {
                    return Err(TypoError::Model(format!(
                        "tree {t_idx}: categorical splits are not supported"
                    )));
                } else {
                    value <= tree.threshold[node]
                };
                let child = if left {
                    tree.left_child[node]
                } else {
                    tree.right_child[node]
                };
                if child < 0 {
                    let leaf_idx = (-child - 1) as usize;
                    let leaf = *tree.leaf_value.get(leaf_idx).ok_or_else(|| {
                        TypoError::Model(format!(
                            "tree {t_idx}: leaf index {leaf_idx} out of range"
                        ))
                    })?;
                    total += leaf;
                    break;
                }
                node = child as usize;
            }
        }
        Ok(total)
    }

    pub fn predict_probability(&self, features: &[f64]) -> Result<f64, TypoError> {
        let raw = self.predict_raw(features)?;
        Ok(1.0 / (1.0 + (-self.sigmoid * raw).exp()))
    }

    pub fn num_trees(&self) -> usize {
        self.trees.len()
    }
}

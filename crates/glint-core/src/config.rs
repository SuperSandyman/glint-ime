//! Minimal, dependency-free configuration parser/validator for Glint IME v0.1.
//!
//! The format is a small TOML subset sufficient for Glint's configuration:
//! `[section]`, `key = value` where value is a quoted string, bool, integer,
//! float, or array of strings. Unknown keys are ignored. Out-of-range numeric
//! values are clamped to safe defaults and recorded as warnings.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::types::{KeyInput, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchKey {
    pub key: KeyInput,
    pub modifiers: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub layout: String,
    pub switch_keys_raw: Vec<String>,
    pub switch_keys: Vec<SwitchKey>,
    pub deadline_ms: u64,
    pub preview_count: usize,
    pub preview_delay_ms: u64,
    pub max_candidates: usize,
    pub context_chars: usize,
    pub model_id: String,
    pub model_lib_path: String,
    pub model_dir: String,
    pub model_threads: u32,
    pub model_lm_quant: i32,
    pub typo_auto: f64,
    pub typo_show: f64,
    pub history_enabled: bool,
    pub history_max_entries: usize,
    pub theme_id: String,
    pub warnings: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        let mut c = Config {
            layout: "us".to_string(),
            switch_keys_raw: vec!["Shift+Space".to_string(), "Ctrl+Space".to_string()],
            switch_keys: Vec::new(),
            deadline_ms: 250,
            preview_count: 3,
            preview_delay_ms: 50,
            max_candidates: 8,
            context_chars: 40,
            model_id: "mitsume-v1-nano".to_string(),
            model_lib_path: String::new(),
            model_dir: String::new(),
            model_threads: 2,
            model_lm_quant: 3,
            typo_auto: 0.905,
            typo_show: 0.40,
            history_enabled: true,
            history_max_entries: 1000,
            theme_id: "auto".to_string(),
            warnings: Vec::new(),
        };
        c.rebuild_switch_keys();
        c
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        if !path.exists() {
            return Ok(Config::default());
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::Io(format!("{}: {e}", path.display())))?;
        Config::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let mut config = Config::default();
        let mut warnings: Vec<String> = Vec::new();
        let mut section = String::new();
        let mut saw_switch_keys = false;
        for (line_no, raw_line) in text.lines().enumerate() {
            let line = strip_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') {
                if !line.ends_with(']') {
                    return Err(ConfigError::Syntax(format!(
                        "line {}: malformed section header",
                        line_no + 1
                    )));
                }
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }
            let Some((lhs, rhs)) = line.split_once('=') else {
                return Err(ConfigError::Syntax(format!(
                    "line {}: expected key = value",
                    line_no + 1
                )));
            };
            let key = lhs.trim().to_ascii_lowercase();
            let value = rhs.trim();
            let full_key = if section.is_empty() {
                key.clone()
            } else {
                format!("{section}.{key}")
            };
            match full_key.as_str() {
                "keys.layout" | "layout" => config.layout = parse_string(value, line_no)?,
                "keys.switch_keys" | "switch_keys" => {
                    let list = parse_string_array(value, line_no)?;
                    config.switch_keys_raw = list;
                    saw_switch_keys = true;
                }
                "conversion.deadline_ms" | "deadline_ms" => {
                    let v = parse_u64(value, line_no)?;
                    if !(10..=10_000).contains(&v) {
                        warnings.push(format!(
                            "line {}: deadline_ms {v} out of range, using 250",
                            line_no + 1
                        ));
                        config.deadline_ms = 250;
                    } else {
                        config.deadline_ms = v;
                    }
                }
                "conversion.max_candidates" | "max_candidates" => {
                    let v = parse_u64(value, line_no)?;
                    config.max_candidates = v.clamp(1, 16) as usize;
                    if v > 16 || v < 1 {
                        warnings.push(format!(
                            "line {}: max_candidates {v} clamped to {}",
                            line_no + 1,
                            config.max_candidates
                        ));
                    }
                }
                "conversion.preview_count" => {
                    config.preview_count = parse_u64(value, line_no)?.min(8) as usize;
                }
                "conversion.preview_delay_ms" => {
                    config.preview_delay_ms = parse_u64(value, line_no)?.clamp(10, 500);
                }
                "conversion.context_chars" | "context_chars" => {
                    config.context_chars = parse_u64(value, line_no)?.min(200) as usize;
                }
                "model.id" => config.model_id = parse_string(value, line_no)?,
                "model.lib_path" => config.model_lib_path = parse_string(value, line_no)?,
                "model.model_dir" => config.model_dir = parse_string(value, line_no)?,
                "model.threads" => {
                    let v = parse_u64(value, line_no)?;
                    config.model_threads = v.clamp(1, 32) as u32;
                }
                "model.lm_quant" => {
                    let v = parse_i64(value, line_no)?;
                    config.model_lm_quant = if (0..=6).contains(&v) { v as i32 } else { 3 };
                }
                "typo.auto" => config.typo_auto = parse_f64(value, line_no)?.clamp(0.0, 1.0),
                "typo.show" => config.typo_show = parse_f64(value, line_no)?.clamp(0.0, 1.0),
                "history.enabled" => config.history_enabled = parse_bool(value, line_no)?,
                "history.max_entries" => {
                    config.history_max_entries =
                        parse_u64(value, line_no)?.clamp(1, 100_000) as usize;
                }
                // These presentation settings are consumed by glint-ffi.
                "theme.glow_enabled" | "theme.reduce_motion" => { parse_bool(value, line_no)?; }
                "theme.glow_duration_ms" => { parse_u64(value, line_no)?; }
                "theme.glow_intensity" => { parse_f64(value, line_no)?; }
                "theme.id" => config.theme_id = parse_string(value, line_no)?,
                _ => {
                    warnings.push(format!("line {}: unknown key ignored: {full_key}", line_no + 1));
                }
            }
        }
        if !saw_switch_keys {
            config.rebuild_switch_keys();
        } else {
            config.rebuild_switch_keys();
        }
        config.warnings = warnings;
        if config.typo_show > config.typo_auto {
            config.warnings.push(format!(
                "typo.show {} > typo.auto {}, swapped",
                config.typo_show, config.typo_auto
            ));
            std::mem::swap(&mut config.typo_show, &mut config.typo_auto);
        }
        if config.layout.is_empty() {
            config.layout = "us".to_string();
        }
        Ok(config)
    }

    fn rebuild_switch_keys(&mut self) {
        self.switch_keys.clear();
        for raw in &self.switch_keys_raw {
            if let Some(parsed) = parse_switch_key(raw) {
                self.switch_keys.push(parsed);
            } else {
                self.warnings
                    .push(format!("invalid switch key ignored: {raw}"));
            }
        }
    }

    /// Returns true when the key + modifier mask matches a configured switch key.
    pub fn matches_switch_key(&self, key: &KeyInput, modifiers: u32) -> bool {
        self.switch_keys
            .iter()
            .any(|sk| &sk.key == key && (sk.modifiers & modifiers) == sk.modifiers)
    }

    pub fn switch_keys_strings(&self) -> Vec<String> {
        self.switch_keys_raw.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    Io(String),
    Syntax(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(msg) | ConfigError::Syntax(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ConfigError {}

fn strip_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quote {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
            continue;
        }
        if ch == '#' && !in_quote {
            return &line[..idx];
        }
    }
    line
}

fn parse_string(value: &str, line_no: usize) -> Result<String, ConfigError> {
    let v = value.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some(other) => out.push(other),
                    None => break,
                }
            } else {
                out.push(c);
            }
        }
        Ok(out)
    } else if v.is_empty() {
        Ok(String::new())
    } else {
        Err(ConfigError::Syntax(format!(
            "line {}: expected quoted string, got {v}",
            line_no + 1
        )))
    }
}

fn parse_string_array(value: &str, line_no: usize) -> Result<Vec<String>, ConfigError> {
    let v = value.trim();
    if !(v.starts_with('[') && v.ends_with(']')) {
        return Err(ConfigError::Syntax(format!(
            "line {}: expected string array",
            line_no + 1
        )));
    }
    let inner = &v[1..v.len() - 1];
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quote = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_quote && ch == '\\' {
            escaped = true;
            current.push(ch);
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
            current.push(ch);
            continue;
        }
        if ch == ',' && !in_quote {
            let item = current.trim();
            if !item.is_empty() {
                out.push(parse_string(item, line_no)?);
            }
            current.clear();
            continue;
        }
        current.push(ch);
    }
    if in_quote {
        return Err(ConfigError::Syntax(format!(
            "line {}: unterminated string in array",
            line_no + 1
        )));
    }
    let item = current.trim();
    if !item.is_empty() {
        out.push(parse_string(item, line_no)?);
    }
    Ok(out)
}

fn parse_bool(value: &str, line_no: usize) -> Result<bool, ConfigError> {
    match value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(ConfigError::Syntax(format!(
            "line {}: expected bool, got {other}",
            line_no + 1
        ))),
    }
}

fn parse_i64(value: &str, line_no: usize) -> Result<i64, ConfigError> {
    value
        .trim()
        .parse::<i64>()
        .map_err(|_| ConfigError::Syntax(format!("line {}: expected integer", line_no + 1)))
}

fn parse_u64(value: &str, line_no: usize) -> Result<u64, ConfigError> {
    let v = parse_i64(value, line_no)?;
    if v < 0 {
        return Err(ConfigError::Syntax(format!(
            "line {}: expected non-negative integer",
            line_no + 1
        )));
    }
    Ok(v as u64)
}

fn parse_f64(value: &str, line_no: usize) -> Result<f64, ConfigError> {
    value
        .trim()
        .parse::<f64>()
        .map_err(|_| ConfigError::Syntax(format!("line {}: expected number", line_no + 1)))
}

/// Parse a switch-key specification such as `Shift+Space` or `Ctrl+Alt+Space`.
pub fn parse_switch_key(spec: &str) -> Option<SwitchKey> {
    let mut modifiers = 0u32;
    let mut key_part: Option<&str> = None;
    for part in spec.split('+') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "shift" => modifiers |= MOD_SHIFT,
            "ctrl" | "control" => modifiers |= MOD_CTRL,
            "alt" | "option" => modifiers |= MOD_ALT,
            "super" | "meta" | "win" => modifiers |= MOD_SUPER,
            _ => {
                if key_part.is_some() {
                    return None;
                }
                key_part = Some(trimmed);
            }
        }
    }
    let key = KeyInput::parse(key_part?)?;
    Some(SwitchKey { key, modifiers })
}

pub fn default_config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("glint-ime");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config").join("glint-ime");
        }
    }
    PathBuf::from("glint-ime-config")
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_DATA_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("glint-ime");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".local").join("share").join("glint-ime");
        }
    }
    PathBuf::from("glint-ime-data")
}

pub fn default_config_path() -> PathBuf {
    default_config_dir().join("config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_config() {
        let cfg = Config::parse(
            r#"
# sample
[keys]
layout = "us"
switch_keys = ["Shift+Space", "Ctrl+Space", "Alt+`"]
[conversion]
deadline_ms = 400
max_candidates = 6
[model]
id = "mitsume-v1-nano"
lib_path = "/tmp/lib.so"
model_dir = "/tmp/model"
threads = 2
lm_quant = 3
[typo]
auto = 0.905
show = 0.4
[history]
enabled = false
max_entries = 50
[theme]
id = "auto"
"#,
        )
        .expect("parse");
        assert_eq!(cfg.layout, "us");
        assert_eq!(cfg.deadline_ms, 400);
        assert_eq!(cfg.max_candidates, 6);
        assert_eq!(cfg.model_dir, "/tmp/model");
        assert!(!cfg.history_enabled);
        assert_eq!(cfg.history_max_entries, 50);
        assert_eq!(cfg.switch_keys.len(), 3);
        assert!(cfg.matches_switch_key(&KeyInput::Space, MOD_SHIFT));
        assert!(cfg.matches_switch_key(&KeyInput::Space, MOD_CTRL));
        assert!(!cfg.matches_switch_key(&KeyInput::Space, 0));
    }

    #[test]
    fn clamps_bad_values_and_records_warnings() {
        let cfg = Config::parse(
            r#"
[conversion]
deadline_ms = 1
max_candidates = 100
[typo]
auto = 0.2
show = 0.8
"#,
        )
        .expect("parse");
        assert_eq!(cfg.deadline_ms, 250);
        assert_eq!(cfg.max_candidates, 16);
        assert!(cfg.typo_show <= cfg.typo_auto);
        assert!(!cfg.warnings.is_empty());
    }

    #[test]
    fn syntax_error_is_reported() {
        assert!(Config::parse("[keys\nlayout = \"us\"").is_err());
        assert!(Config::parse("[keys]\nlayout = us").is_err());
    }
}

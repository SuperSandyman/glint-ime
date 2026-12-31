//! Declarative `ThemeSpec` (TOML), validation rules and error types.

use crate::color::Color;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

pub const THEME_SCHEMA_VERSION: u32 = 1;
pub const MAX_THEME_FILE_BYTES: usize = 32 * 1024;
pub const MAX_THEME_PACKS: usize = 64;
pub const MAX_ID_LEN: usize = 64;
pub const MAX_NAME_CHARS: usize = 128;
pub const MAX_FONT_FAMILY_CHARS: usize = 128;
pub const MAX_COLORS: usize = 32;
pub const MIN_GLOW_DURATION_MS: u16 = 120;
pub const MAX_GLOW_DURATION_MS: u16 = 180;
pub const DEFAULT_GLOW_DURATION_MS: u16 = 150;
pub const MAX_GLOW_INTENSITY: f32 = 0.35;
pub const DEFAULT_GLOW_INTENSITY: f32 = 0.20;
pub const MIN_FONT_SIZE: f32 = 6.0;
pub const MAX_FONT_SIZE: f32 = 72.0;

pub const CORE_COLOR_KEYS: [&str; 5] = [
    "background",
    "foreground",
    "accent",
    "selection_background",
    "selection_foreground",
];
pub const ALLOWED_COLOR_KEYS: [&str; 8] = [
    "background",
    "foreground",
    "accent",
    "selection_background",
    "selection_foreground",
    "highlight",
    "border",
    "muted",
];

fn default_base() -> String {
    "breeze-light".to_string()
}

fn default_schema_version() -> u32 {
    THEME_SCHEMA_VERSION
}

fn default_glow_duration() -> u16 {
    DEFAULT_GLOW_DURATION_MS
}

fn default_glow_intensity() -> f32 {
    DEFAULT_GLOW_INTENSITY
}

fn default_true() -> bool {
    true
}

/// Palette map inside a `ThemeSpec` (color key → `#rrggbb[aa]`).
pub type ThemePaletteMap = BTreeMap<String, String>;

/// Glow/animation parameters from a theme spec.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlowSpec {
    #[serde(default = "default_glow_duration")]
    pub duration_ms: u16,
    #[serde(default = "default_glow_intensity")]
    pub intensity: f32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for GlowSpec {
    fn default() -> Self {
        Self {
            duration_ms: DEFAULT_GLOW_DURATION_MS,
            intensity: DEFAULT_GLOW_INTENSITY,
            enabled: true,
        }
    }
}

/// Optional font hint. Fonts never affect input behavior.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FontSpec {
    pub family: String,
    #[serde(default)]
    pub size: Option<f32>,
}

/// Declarative theme description parsed from TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeSpec {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default = "default_base")]
    pub base: String,
    #[serde(default)]
    pub colors: ThemePaletteMap,
    #[serde(default)]
    pub glow: GlowSpec,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default)]
    pub font: Option<FontSpec>,
}

impl ThemeSpec {
    /// Parse TOML without semantic validation (size limit still enforced).
    pub fn parse_toml(input: &str) -> Result<Self, ThemeError> {
        if input.len() > MAX_THEME_FILE_BYTES {
            return Err(ThemeError::Parse {
                path: None,
                message: format!(
                    "theme file size {} exceeds limit {} bytes",
                    input.len(),
                    MAX_THEME_FILE_BYTES
                ),
            });
        }
        toml::from_str::<ThemeSpec>(input).map_err(|e| ThemeError::Parse {
            path: None,
            message: e.to_string(),
        })
    }

    /// Parse and validate TOML.
    pub fn from_toml_str(input: &str) -> Result<Self, ThemeError> {
        let spec = Self::parse_toml(input)?;
        validate_theme(&spec)?;
        Ok(spec)
    }

    /// Validate this spec.
    pub fn validate(&self) -> Result<(), ThemeError> {
        validate_theme(self)
    }
}

/// One validation finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub field: String,
    pub message: String,
}

impl ValidationIssue {
    fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

/// Theme errors (IO, parse, validation, export).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeError {
    Io { path: Option<String>, message: String },
    Parse { path: Option<String>, message: String },
    Validation(Vec<ValidationIssue>),
    InvalidRequest(String),
    Export(String),
}

impl ThemeError {
    /// Attach a source path to parse/io errors and convert validation issues
    /// into a path-tagged parse error when a file is being loaded.
    pub fn with_path(self, path: &Path) -> Self {
        let p = Some(path.display().to_string());
        match self {
            ThemeError::Io { message, .. } => ThemeError::Io { path: p, message },
            ThemeError::Parse { message, .. } => ThemeError::Parse { path: p, message },
            ThemeError::Validation(issues) => ThemeError::Parse {
                path: p,
                message: format_validation_issues(&issues),
            },
            other => other,
        }
    }
}

fn format_validation_issues(issues: &[ValidationIssue]) -> String {
    issues
        .iter()
        .map(|i| format!("{}: {}", i.field, i.message))
        .collect::<Vec<_>>()
        .join("; ")
}

impl fmt::Display for ThemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ThemeError::Io { path: Some(p), message } => write!(f, "theme io error at {p}: {message}"),
            ThemeError::Io { path: None, message } => write!(f, "theme io error: {message}"),
            ThemeError::Parse { path: Some(p), message } => write!(f, "theme parse error at {p}: {message}"),
            ThemeError::Parse { path: None, message } => write!(f, "theme parse error: {message}"),
            ThemeError::Validation(issues) => write!(f, "theme validation error: {}", format_validation_issues(issues)),
            ThemeError::InvalidRequest(message) => write!(f, "invalid theme request: {message}"),
            ThemeError::Export(message) => write!(f, "theme export error: {message}"),
        }
    }
}

impl std::error::Error for ThemeError {}

/// Safe lowercase identifier used for theme ids and base names (also safe as
/// a directory component for classicui export).
pub fn is_safe_identifier(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_ID_LEN || s.contains("..") {
        return false;
    }
    let mut chars = s.chars();
    let first = match chars.next() {
        Some(c) => c,
        None => return false,
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

fn is_builtin_base(base: &str) -> bool {
    matches!(base, "breeze-light" | "breeze-dark")
}

/// Validate a `ThemeSpec`; returns all findings, or `Ok(())`.
pub fn validate_theme(spec: &ThemeSpec) -> Result<(), ThemeError> {
    let mut issues = Vec::new();

    if spec.schema_version != THEME_SCHEMA_VERSION {
        issues.push(ValidationIssue::new(
            "schema_version",
            format!(
                "unsupported schema version {} (supported: {})",
                spec.schema_version, THEME_SCHEMA_VERSION
            ),
        ));
    }
    if !is_safe_identifier(&spec.id) {
        issues.push(ValidationIssue::new(
            "id",
            "id must be 1..=64 chars of [a-z0-9][a-z0-9._-]* without '..'",
        ));
    }
    let name_len = spec.name.chars().count();
    if spec.name.trim().is_empty() || name_len > MAX_NAME_CHARS || spec.name.chars().any(|c| c.is_control()) {
        issues.push(ValidationIssue::new(
            "name",
            format!("name must be non-empty, <= {MAX_NAME_CHARS} chars, without control characters"),
        ));
    }
    if !is_safe_identifier(&spec.base) {
        issues.push(ValidationIssue::new(
            "base",
            "base must be a safe identifier (breeze-light, breeze-dark or a custom id)",
        ));
    }
    if spec.colors.len() > MAX_COLORS {
        issues.push(ValidationIssue::new(
            "colors",
            format!("at most {MAX_COLORS} palette keys are allowed"),
        ));
    }
    for (key, value) in &spec.colors {
        if !ALLOWED_COLOR_KEYS.contains(&key.as_str()) {
            issues.push(ValidationIssue::new(
                format!("colors.{key}"),
                format!("unknown palette key '{key}'"),
            ));
            continue;
        }
        if let Err(err) = Color::parse_hex(value) {
            issues.push(ValidationIssue::new(format!("colors.{key}"), err.message));
        }
    }
    if !is_builtin_base(&spec.base) {
        for key in CORE_COLOR_KEYS {
            if !spec.colors.contains_key(key) {
                issues.push(ValidationIssue::new(
                    format!("colors.{key}"),
                    format!("required when base '{}' is not a built-in Breeze base", spec.base),
                ));
            }
        }
    }
    // Glow validation: 120..=180 ms and low intensity (<= 0.35).
    if !(MIN_GLOW_DURATION_MS..=MAX_GLOW_DURATION_MS).contains(&spec.glow.duration_ms) {
        issues.push(ValidationIssue::new(
            "glow.duration_ms",
            format!(
                "duration_ms must be within {}..={} (got {})",
                MIN_GLOW_DURATION_MS, MAX_GLOW_DURATION_MS, spec.glow.duration_ms
            ),
        ));
    }
    if !spec.glow.intensity.is_finite()
        || spec.glow.intensity < 0.0
        || spec.glow.intensity > MAX_GLOW_INTENSITY
    {
        issues.push(ValidationIssue::new(
            "glow.intensity",
            format!(
                "intensity must be finite and within 0.0..={} (got {})",
                MAX_GLOW_INTENSITY, spec.glow.intensity
            ),
        ));
    }
    if let Some(font) = &spec.font {
        let family_len = font.family.chars().count();
        if font.family.trim().is_empty()
            || family_len > MAX_FONT_FAMILY_CHARS
            || font.family.chars().any(|c| c.is_control())
        {
            issues.push(ValidationIssue::new(
                "font.family",
                format!("family must be non-empty, <= {MAX_FONT_FAMILY_CHARS} chars, without control characters"),
            ));
        }
        if let Some(size) = font.size {
            if !size.is_finite() || !(MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&size) {
                issues.push(ValidationIssue::new(
                    "font.size",
                    format!("size must be finite and within {MIN_FONT_SIZE}..={MAX_FONT_SIZE}"),
                ));
            }
        }
    }

    if issues.is_empty() {
        Ok(())
    } else {
        Err(ThemeError::Validation(issues))
    }
}

/// Load and validate one theme TOML file (size-limited before reading).
pub fn load_theme_file(path: &Path) -> Result<ThemeSpec, ThemeError> {
    let meta = fs::metadata(path).map_err(|e| ThemeError::Io {
        path: Some(path.display().to_string()),
        message: e.to_string(),
    })?;
    if !meta.is_file() {
        return Err(ThemeError::Parse {
            path: Some(path.display().to_string()),
            message: "not a regular file".to_string(),
        });
    }
    if meta.len() > MAX_THEME_FILE_BYTES as u64 {
        return Err(ThemeError::Parse {
            path: Some(path.display().to_string()),
            message: format!(
                "theme file size {} exceeds limit {} bytes",
                meta.len(),
                MAX_THEME_FILE_BYTES
            ),
        });
    }
    let bytes = fs::read(path).map_err(|e| ThemeError::Io {
        path: Some(path.display().to_string()),
        message: e.to_string(),
    })?;
    let text = String::from_utf8(bytes).map_err(|e| ThemeError::Parse {
        path: Some(path.display().to_string()),
        message: format!("invalid UTF-8: {e}"),
    })?;
    ThemeSpec::from_toml_str(&text).map_err(|e| e.with_path(path))
}

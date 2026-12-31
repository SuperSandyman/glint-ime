//! System Breeze Light/Dark and accent detection.
//!
//! Sources (highest priority first):
//! 1. `GLINT_THEME_BASE` (`breeze-light` / `breeze-dark` / `light` / `dark`)
//!    and `GLINT_ACCENT_COLOR` (or `GLINT_ACCENT`) for deterministic overrides.
//! 2. `$XDG_CONFIG_HOME/kdeglobals` (`[General] ColorScheme`, `[General]
//!    AccentColor`, `[Colors:Selection] BackgroundNormal`, `[Colors:Window]
//!    BackgroundNormal`).
//! 3. `GTK_THEME` (contains `dark`).
//! 4. Built-in Breeze Light fallback with an explicit reason.
//!
//! Unreadable or invalid values are reported as warnings and never panic.

use crate::color::{Color, ColorError};
use crate::provider::{BREEZE_DARK_ID, BREEZE_LIGHT_ID};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Breeze variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreezeVariant {
    Light,
    Dark,
}

impl BreezeVariant {
    pub fn theme_id(self) -> &'static str {
        match self {
            BreezeVariant::Light => BREEZE_LIGHT_ID,
            BreezeVariant::Dark => BREEZE_DARK_ID,
        }
    }

    pub fn base_name(self) -> &'static str {
        match self {
            BreezeVariant::Light => "breeze-light",
            BreezeVariant::Dark => "breeze-dark",
        }
    }
}

/// Result of system theme/accent detection.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemThemeInfo {
    pub variant: BreezeVariant,
    pub accent: Option<Color>,
    pub variant_source: String,
    pub accent_source: Option<String>,
    pub warnings: Vec<String>,
    /// True when the variant was actually obtained from the system/env;
    /// false means we fell back to the built-in Breeze Light preset.
    pub system_available: bool,
}

impl SystemThemeInfo {
    pub fn fallback_warnings(&self) -> Vec<String> {
        self.warnings.clone()
    }
}

/// Injectable inputs for deterministic detection in tests and isolated runs.
#[derive(Debug, Clone, Default)]
pub struct SystemThemeSource {
    /// Directory that may contain `kdeglobals` (usually `$XDG_CONFIG_HOME`).
    pub config_home: Option<PathBuf>,
    pub env_theme_base: Option<String>,
    pub env_accent: Option<String>,
    pub env_gtk_theme: Option<String>,
}

impl SystemThemeSource {
    /// Read the environment once to build a detection source.
    pub fn from_env() -> Self {
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            });
        let env_theme_base = std::env::var("GLINT_THEME_BASE").ok();
        let env_accent = std::env::var("GLINT_ACCENT_COLOR")
            .ok()
            .or_else(|| std::env::var("GLINT_ACCENT").ok());
        let env_gtk_theme = std::env::var("GTK_THEME").ok();
        Self {
            config_home,
            env_theme_base,
            env_accent,
            env_gtk_theme,
        }
    }

    /// Source rooted at an explicit config home (isolated tests), no env.
    pub fn with_config_home(config_home: impl Into<PathBuf>) -> Self {
        Self {
            config_home: Some(config_home.into()),
            ..Self::default()
        }
    }

    /// Source with explicit env-like overrides, no config home.
    pub fn with_env_overrides(theme_base: Option<&str>, accent: Option<&str>) -> Self {
        Self {
            config_home: None,
            env_theme_base: theme_base.map(|s| s.to_string()),
            env_accent: accent.map(|s| s.to_string()),
            env_gtk_theme: None,
        }
    }

    /// Detect Breeze variant and accent from the configured inputs.
    pub fn detect(&self) -> SystemThemeInfo {
        let mut warnings = Vec::new();
        let mut variant: Option<BreezeVariant> = None;
        let mut variant_source = String::new();
        let mut accent: Option<Color> = None;
        let mut accent_source: Option<String> = None;

        // 1) Explicit GLINT_THEME_BASE override.
        if let Some(raw) = &self.env_theme_base {
            match parse_variant(raw) {
                Some(v) => {
                    variant = Some(v);
                    variant_source = "env:GLINT_THEME_BASE".to_string();
                }
                None => warnings.push(format!(
                    "ignored invalid GLINT_THEME_BASE='{raw}' (expected breeze-light/breeze-dark/light/dark)"
                )),
            }
        }

        // 2) Explicit GLINT_ACCENT_COLOR override.
        if let Some(raw) = &self.env_accent {
            match parse_color_value(raw) {
                Ok(c) => {
                    accent = Some(c);
                    accent_source = Some("env:GLINT_ACCENT_COLOR".to_string());
                }
                Err(err) => warnings.push(format!("ignored invalid GLINT_ACCENT_COLOR: {err}")),
            }
        }

        // 3) kdeglobals.
        let mut kde_loaded = false;
        if let Some(config_home) = &self.config_home {
            let kdeglobals_path = config_home.join("kdeglobals");
            match read_kdeglobals(&kdeglobals_path) {
                Ok(Some(kde)) => {
                    kde_loaded = true;
                    if variant.is_none() {
                        if let Some(v) = kde_variant(&kde, &mut warnings) {
                            variant = Some(v);
                            variant_source = "kdeglobals".to_string();
                        }
                    }
                    if accent.is_none() {
                        if let Some((c, src)) = kde_accent(&kde, &mut warnings) {
                            accent = Some(c);
                            accent_source = Some(format!("kdeglobals:{src}"));
                        }
                    }
                }
                Ok(None) => {
                    warnings.push(format!(
                        "kdeglobals not found at {}; using fallback detection",
                        kdeglobals_path.display()
                    ));
                }
                Err(message) => {
                    warnings.push(format!(
                        "failed to read kdeglobals at {}: {message}",
                        kdeglobals_path.display()
                    ));
                }
            }
        }

        // 4) GTK_THEME hint if still unknown.
        if variant.is_none() {
            if let Some(gtk) = &self.env_gtk_theme {
                let lower = gtk.to_ascii_lowercase();
                if lower.contains("dark") {
                    variant = Some(BreezeVariant::Dark);
                    variant_source = "env:GTK_THEME".to_string();
                } else if lower.contains("light") {
                    variant = Some(BreezeVariant::Light);
                    variant_source = "env:GTK_THEME".to_string();
                }
            }
        }

        let system_available = variant.is_some();
        let (variant, variant_source) = match variant {
            Some(v) => (v, variant_source),
            None => {
                warnings.push(
                    "system Breeze theme unavailable; falling back to built-in glint-breeze-light"
                        .to_string(),
                );
                (BreezeVariant::Light, "fallback".to_string())
            }
        };

        // Avoid unused warning variable lint in path where kde missing.
        let _ = kde_loaded;

        SystemThemeInfo {
            variant,
            accent,
            variant_source,
            accent_source,
            warnings,
            system_available,
        }
    }
}

fn parse_variant(raw: &str) -> Option<BreezeVariant> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "breeze-light" | "light" | BREEZE_LIGHT_ID => Some(BreezeVariant::Light),
        "breeze-dark" | "dark" | BREEZE_DARK_ID => Some(BreezeVariant::Dark),
        _ => None,
    }
}

fn read_kdeglobals(path: &Path) -> Result<Option<BTreeMap<(String, String), String>>, String> {
    match fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err("not a regular file".to_string());
            }
            if meta.len() > 2 * 1024 * 1024 {
                return Err("file exceeds 2 MiB read limit".to_string());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    Ok(Some(parse_ini(&text)))
}

fn parse_ini(text: &str) -> BTreeMap<(String, String), String> {
    let mut map = BTreeMap::new();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim().to_string();
            let value = value.trim().to_string();
            if !key.is_empty() {
                map.insert((section.clone(), key), value);
            }
        }
    }
    map
}

fn kde_variant(kde: &BTreeMap<(String, String), String>, warnings: &mut Vec<String>) -> Option<BreezeVariant> {
    if let Some(scheme) = kde.get(&("General".to_string(), "ColorScheme".to_string())) {
        let lower = scheme.to_ascii_lowercase();
        if lower.contains("dark") {
            return Some(BreezeVariant::Dark);
        }
        if lower.contains("light") {
            return Some(BreezeVariant::Light);
        }
        warnings.push(format!(
            "unrecognized kdeglobals ColorScheme='{scheme}'; inferring from window background"
        ));
    }
    for section in ["Colors:Window", "Colors:View"] {
        if let Some(raw) = kde.get(&(section.to_string(), "BackgroundNormal".to_string())) {
            match parse_color_value(raw) {
                Ok(color) => {
                    let luminance = color.relative_luminance();
                    return Some(if luminance < 0.5 {
                        BreezeVariant::Dark
                    } else {
                        BreezeVariant::Light
                    });
                }
                Err(err) => warnings.push(format!(
                    "ignored invalid kdeglobals [{section}] BackgroundNormal='{raw}': {err}"
                )),
            }
        }
    }
    None
}

fn kde_accent(
    kde: &BTreeMap<(String, String), String>,
    warnings: &mut Vec<String>,
) -> Option<(Color, &'static str)> {
    if let Some(raw) = kde.get(&("General".to_string(), "AccentColor".to_string())) {
        match parse_color_value(raw) {
            Ok(c) => return Some((c, "General.AccentColor")),
            Err(err) => warnings.push(format!(
                "ignored invalid kdeglobals [General] AccentColor='{raw}': {err}"
            )),
        }
    }
    if let Some(raw) = kde.get(&("Colors:Selection".to_string(), "BackgroundNormal".to_string())) {
        match parse_color_value(raw) {
            Ok(c) => return Some((c, "Colors:Selection.BackgroundNormal")),
            Err(err) => warnings.push(format!(
                "ignored invalid kdeglobals [Colors:Selection] BackgroundNormal='{raw}': {err}"
            )),
        }
    }
    None
}

/// Parse `#rrggbb[aa]` or KDE decimal `r,g,b` / `r,g,b,a`.
pub fn parse_color_value(raw: &str) -> Result<Color, ColorError> {
    let trimmed = raw.trim();
    if trimmed.starts_with('#') {
        return Color::parse_hex(trimmed);
    }
    let parts: Vec<&str> = trimmed.split(',').map(|s| s.trim()).collect();
    if parts.len() != 3 && parts.len() != 4 {
        return Err(ColorError {
            message: format!("'{raw}' is neither '#rrggbb' nor 'r,g,b'"),
        });
    }
    let mut channels = [0u8; 4];
    for (i, part) in parts.iter().enumerate() {
        let value: u16 = part
            .parse()
            .map_err(|_| ColorError {
                message: format!("'{raw}' has non-numeric channel '{part}'"),
            })?;
        if value > 255 {
            return Err(ColorError {
                message: format!("'{raw}' channel '{part}' is out of 0..=255"),
            });
        }
        channels[i] = value as u8;
    }
    Ok(Color {
        r: channels[0],
        g: channels[1],
        b: channels[2],
        a: if parts.len() == 4 { channels[3] } else { 255 },
    })
}

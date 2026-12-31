//! `ThemeManager`: theme selection, system Breeze/accent resolution, palette
//! merging, validation fallback and classicui export entry points.
//!
//! The manager is deliberately isolated from input state, candidate ranking
//! and key handling: it only resolves visual data and never accepts or returns
//! input/key/ranking events.

use crate::color::{readable_foreground, Color};
use crate::export::{self, ExportReport};
use crate::glow::{GlintAnimation, GlowParams, PresentationMode};
use crate::provider::{
    ThemeProvider, ThemeWarning, BREEZE_DARK_BASE, BREEZE_DARK_ID, BREEZE_DARK_TOML,
    BREEZE_LIGHT_BASE, BREEZE_LIGHT_ID, BREEZE_LIGHT_TOML,
};
use crate::spec::{validate_theme, FontSpec, ThemeError, ThemeSpec};
use crate::system::{BreezeVariant, SystemThemeInfo, SystemThemeSource};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Breeze palette defaults used for built-in presets and inheritance.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPalette {
    pub background: Color,
    pub foreground: Color,
    pub accent: Color,
    pub selection_background: Color,
    pub selection_foreground: Color,
    pub highlight: Color,
    pub border: Color,
    pub muted: Color,
}

/// Fallback reason returned when a requested theme cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackReason {
    pub code: String,
    pub message: String,
}

impl FallbackReason {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Fully resolved theme ready for UI/export.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTheme {
    pub spec: ThemeSpec,
    pub palette: ResolvedPalette,
    pub glow: GlowParams,
    pub reduce_motion: bool,
    pub font: Option<FontSpec>,
    /// Provenance label (`builtin`, `user:<path>`, `system`, `fallback`).
    pub source: String,
    pub fallback_reason: Option<FallbackReason>,
    pub warnings: Vec<String>,
}

impl ResolvedTheme {
    pub fn id(&self) -> &str {
        &self.spec.id
    }

    pub fn glow(&self) -> &GlowParams {
        &self.glow
    }

    /// Whether the Glint glow animation may run given the system motion flag.
    pub fn can_animate(&self, motion_reduced: bool) -> bool {
        self.glow.can_animate(motion_reduced)
    }

    /// Glow animation vs standard classicui fallback.
    pub fn presentation(&self, motion_reduced: bool) -> PresentationMode {
        if self.can_animate(motion_reduced) {
            PresentationMode::GlintGlow(self.glow.clone())
        } else {
            PresentationMode::StandardClassicUi
        }
    }

    /// True if a fallback to Breeze happened while resolving this theme.
    pub fn used_fallback(&self) -> bool {
        self.fallback_reason.is_some()
    }
}

/// Current selection mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeSelection {
    Auto,
    Id(String),
}

/// Outcome of `select` / `select_spec`.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionOutcome {
    pub requested: String,
    pub resolved_id: String,
    pub used_fallback: bool,
    pub fallback_reason: Option<FallbackReason>,
    pub warnings: Vec<String>,
}

impl SelectionOutcome {
    pub fn resolved<'a>(&self, manager: &'a ThemeManager) -> &'a ResolvedTheme {
        manager.current()
    }
}

/// Visual theme manager.
#[derive(Debug, Clone)]
pub struct ThemeManager {
    provider: ThemeProvider,
    system_source: SystemThemeSource,
    selection: ThemeSelection,
    resolved: ResolvedTheme,
}

impl ThemeManager {
    /// Create a manager in `auto` mode and immediately resolve it.
    pub fn new(provider: ThemeProvider, system_source: SystemThemeSource) -> Self {
        let mut manager = Self {
            provider,
            system_source,
            selection: ThemeSelection::Auto,
            resolved: fallback_builtin(BreezeVariant::Light, BreezeVariant::Light),
        };
        let outcome = manager.recompute();
        let _ = outcome;
        manager
    }

    /// Validate a `ThemeSpec` (contract API).
    pub fn validate(spec: &ThemeSpec) -> Result<(), ThemeError> {
        validate_theme(spec)
    }

    pub fn provider(&self) -> &ThemeProvider {
        &self.provider
    }

    pub fn system_source(&self) -> &SystemThemeSource {
        &self.system_source
    }

    pub fn selection(&self) -> &ThemeSelection {
        &self.selection
    }

    /// Cached resolved theme (updated on construction, select, refresh).
    pub fn current(&self) -> &ResolvedTheme {
        &self.resolved
    }

    /// Detect current system theme info fresh (Breeze Light/Dark + accent).
    pub fn system_info(&self) -> SystemThemeInfo {
        self.system_source.detect()
    }

    /// Resolve the current selection fresh without mutating cached state.
    /// Includes system Breeze Light/Dark variant and accent detection.
    pub fn resolve(&self) -> ResolvedTheme {
        self.compute().0
    }

    /// Recompute cached resolution (e.g., after system or pack changes) and
    /// return the outcome.
    pub fn refresh(&mut self) -> SelectionOutcome {
        self.recompute()
    }

    /// Select `"auto"` (system Breeze + accent) or a theme id/alias. Invalid
    /// or missing themes fall back to Breeze with a reason.
    pub fn select(&mut self, id_or_auto: &str) -> SelectionOutcome {
        let requested = id_or_auto.trim();
        if requested.is_empty() || requested.eq_ignore_ascii_case("auto") {
            self.selection = ThemeSelection::Auto;
        } else {
            self.selection = ThemeSelection::Id(normalize_alias(requested));
        }
        self.recompute()
    }

    /// Validate and select a spec supplied directly (tests/API). Invalid
    /// specs fall back to Breeze with `invalid_spec` reason.
    pub fn select_spec(&mut self, spec: ThemeSpec) -> SelectionOutcome {
        let requested = spec.id.clone();
        self.selection = ThemeSelection::Id(spec.id.clone());
        let system = self.system_source.detect();
        let mut warnings: Vec<String> = system.warnings.clone();
        match validate_theme(&spec) {
            Ok(()) => match resolve_spec_with_provider(&spec, &self.provider, &system) {
                Ok(mut resolved) => {
                    warnings.extend(std::mem::take(&mut resolved.warnings));
                    resolved.warnings = warnings.clone();
                    resolved.source = "direct".to_string();
                    resolved.fallback_reason = None;
                    let outcome = SelectionOutcome {
                        requested,
                        resolved_id: resolved.id().to_string(),
                        used_fallback: false,
                        fallback_reason: None,
                        warnings,
                    };
                    self.resolved = resolved;
                    outcome
                }
                Err(err) => self.apply_fallback(requested, "invalid_spec", err.to_string(), warnings, &system),
            },
            Err(err) => self.apply_fallback(requested, "invalid_spec", err.to_string(), warnings, &system),
        }
    }

    /// Current glow parameters.
    pub fn glow(&self) -> GlowParams {
        self.resolved.glow.clone()
    }

    /// Whether glow animation may run under system motion reduction.
    pub fn can_animate(&self, motion_reduced: bool) -> bool {
        self.resolved.can_animate(motion_reduced)
    }

    /// Glow animation vs standard classicui fallback presentation.
    pub fn presentation(&self, motion_reduced: bool) -> PresentationMode {
        self.resolved.presentation(motion_reduced)
    }

    /// Convenience: create an animation controller suitable for this theme.
    pub fn new_animation(&self) -> GlintAnimation {
        GlintAnimation::new()
    }

    /// Export the current resolved theme into the exact classicui theme
    /// directory `dir` as `theme.conf` and `glint-theme.toml`.
    pub fn export_fcitx5_classicui(&self, dir: &std::path::Path) -> Result<ExportReport, ThemeError> {
        export::export_fcitx5_classicui(&self.resolved, dir)
    }

    /// Export into `$XDG_DATA_HOME/fcitx5/themes/<theme-id>/` (the caller
    /// supplies the isolated or real XDG data home explicitly).
    pub fn export_fcitx5_classicui_to_data_home(
        &self,
        xdg_data_home: &std::path::Path,
    ) -> Result<ExportReport, ThemeError> {
        let dir = export::fcitx5_classicui_theme_dir(xdg_data_home, self.resolved.id())?;
        self.export_fcitx5_classicui(&dir)
    }

    fn recompute(&mut self) -> SelectionOutcome {
        let (resolved, outcome) = self.compute();
        self.resolved = resolved;
        outcome
    }

    fn compute(&self) -> (ResolvedTheme, SelectionOutcome) {
        let selection = self.selection.clone();
        let system = self.system_source.detect();
        let catalog = self.provider.discover();
        let mut warnings: Vec<String> = system.warnings.clone();
        warnings.extend(catalog.warnings.iter().map(ThemeWarning::message));

        match &selection {
            ThemeSelection::Auto => {
                if !system.system_available {
                    let target = fallback_builtin(system.variant, system.variant);
                    let mut resolved = target;
                    resolved.warnings = warnings.clone();
                    resolved.source = "fallback".to_string();
                    resolved.fallback_reason = Some(FallbackReason::new(
                        "system_unavailable",
                        "system Breeze theme/accent unavailable; using built-in Breeze preset",
                    ));
                    let outcome = SelectionOutcome {
                        requested: "auto".to_string(),
                        resolved_id: resolved.id().to_string(),
                        used_fallback: true,
                        fallback_reason: resolved.fallback_reason.clone(),
                        warnings,
                    };
                    return (resolved, outcome);
                }
                let target_id = system.variant.theme_id();
                match self.resolve_id_in_catalog(&catalog, target_id, &system, &mut warnings) {
                    Ok(mut resolved) => {
                        resolved.source = "system".to_string();
                        resolved.fallback_reason = None;
                        resolved.warnings = warnings.clone();
                        let outcome = SelectionOutcome {
                            requested: "auto".to_string(),
                            resolved_id: resolved.id().to_string(),
                            used_fallback: false,
                            fallback_reason: None,
                            warnings,
                        };
                        (resolved, outcome)
                    }
                    Err(err) => {
                        let (resolved, reason) =
                            make_fallback(system.variant, "system_resolve_failed", err.to_string(), warnings.clone());
                        let outcome = SelectionOutcome {
                            requested: "auto".to_string(),
                            resolved_id: resolved.id().to_string(),
                            used_fallback: true,
                            fallback_reason: Some(reason),
                            warnings,
                        };
                        (resolved, outcome)
                    }
                }
            }
            ThemeSelection::Id(requested) => {
                match self.resolve_id_in_catalog(&catalog, requested, &system, &mut warnings) {
                    Ok(mut resolved) => {
                        resolved.source = catalog
                            .find(requested)
                            .map(|e| e.source.label())
                            .unwrap_or_else(|| "catalog".to_string());
                        resolved.fallback_reason = None;
                        resolved.warnings = warnings.clone();
                        let outcome = SelectionOutcome {
                            requested: requested.clone(),
                            resolved_id: resolved.id().to_string(),
                            used_fallback: false,
                            fallback_reason: None,
                            warnings,
                        };
                        (resolved, outcome)
                    }
                    Err(err) => {
                        let reason_msg = format!(
                            "theme '{}' not found or invalid; fell back to Breeze ({})",
                            requested, err
                        );
                        let (resolved, reason) =
                            make_fallback(system.variant, "not_found", reason_msg, warnings.clone());
                        let outcome = SelectionOutcome {
                            requested: requested.clone(),
                            resolved_id: resolved.id().to_string(),
                            used_fallback: true,
                            fallback_reason: Some(reason),
                            warnings,
                        };
                        (resolved, outcome)
                    }
                }
            }
        }
    }

    fn resolve_id_in_catalog(
        &self,
        catalog: &crate::provider::ThemeCatalog,
        requested_id: &str,
        system: &SystemThemeInfo,
        warnings: &mut Vec<String>,
    ) -> Result<ResolvedTheme, ThemeError> {
        let entry = catalog
            .find(requested_id)
            .ok_or_else(|| ThemeError::InvalidRequest(format!("theme '{requested_id}' is not in catalog")))?;
        validate_theme(&entry.spec)?;
        let mut resolved = resolve_spec_with_provider(&entry.spec, &self.provider, system)?;
        let _ = &entry.source;
        warnings.extend(std::mem::take(&mut resolved.warnings));
        Ok(resolved)
    }

    fn apply_fallback(
        &mut self,
        requested: String,
        code: &str,
        message: String,
        warnings: Vec<String>,
        system: &SystemThemeInfo,
    ) -> SelectionOutcome {
        let (resolved, reason) = make_fallback(system.variant, code, message, warnings.clone());
        let outcome = SelectionOutcome {
            requested,
            resolved_id: resolved.id().to_string(),
            used_fallback: true,
            fallback_reason: Some(reason),
            warnings,
        };
        self.resolved = resolved;
        outcome
    }
}

fn normalize_alias(id: &str) -> String {
    match id {
        "breeze-light" => BREEZE_LIGHT_ID.to_string(),
        "breeze-dark" => BREEZE_DARK_ID.to_string(),
        other => other.to_string(),
    }
}

fn builtin_palette(variant: BreezeVariant) -> ResolvedPalette {
    let (id, toml) = match variant {
        BreezeVariant::Light => (BREEZE_LIGHT_ID, BREEZE_LIGHT_TOML),
        BreezeVariant::Dark => (BREEZE_DARK_ID, BREEZE_DARK_TOML),
    };
    let spec = ThemeSpec::from_toml_str(toml)
        .unwrap_or_else(|e| panic!("embedded built-in theme {id} must be valid: {e}"));
    palette_from_overrides(&builtin_base_palette(variant), &spec.colors)
        .unwrap_or_else(|e| panic!("embedded built-in palette {id} must be valid: {e}"))
}

fn builtin_base_palette(variant: BreezeVariant) -> ResolvedPalette {
    match variant {
        BreezeVariant::Light => ResolvedPalette {
            background: Color::rgb(0xef, 0xf0, 0xf1),
            foreground: Color::rgb(0x23, 0x26, 0x29),
            accent: Color::rgb(0x3d, 0xae, 0xe9),
            selection_background: Color::rgb(0x3d, 0xae, 0xe9),
            selection_foreground: Color::rgb(0x0b, 0x1a, 0x24),
            highlight: Color::rgb(0x3d, 0xae, 0xe9),
            border: Color::rgb(0xbd, 0xc3, 0xc7),
            muted: Color::rgb(0x7a, 0x7e, 0x83),
        },
        BreezeVariant::Dark => ResolvedPalette {
            background: Color::rgb(0x23, 0x26, 0x29),
            foreground: Color::rgb(0xfc, 0xfc, 0xfc),
            accent: Color::rgb(0x3d, 0xae, 0xe9),
            selection_background: Color::rgb(0x3d, 0xae, 0xe9),
            selection_foreground: Color::rgb(0x0b, 0x1a, 0x24),
            highlight: Color::rgb(0x3d, 0xae, 0xe9),
            border: Color::rgb(0x4d, 0x50, 0x54),
            muted: Color::rgb(0x9a, 0x9d, 0xa1),
        },
    }
}

fn palette_from_overrides(
    base: &ResolvedPalette,
    colors: &BTreeMap<String, String>,
) -> Result<ResolvedPalette, ThemeError> {
    let mut palette = base.clone();
    for (key, raw) in colors {
        let color = Color::parse_hex(raw).map_err(|e| {
            ThemeError::Validation(vec![crate::spec::ValidationIssue {
                field: format!("colors.{key}"),
                message: e.message,
            }])
        })?;
        match key.as_str() {
            "background" => palette.background = color,
            "foreground" => palette.foreground = color,
            "accent" => palette.accent = color,
            "selection_background" => palette.selection_background = color,
            "selection_foreground" => palette.selection_foreground = color,
            "highlight" => palette.highlight = color,
            "border" => palette.border = color,
            "muted" => palette.muted = color,
            other => {
                return Err(ThemeError::Validation(vec![crate::spec::ValidationIssue {
                    field: format!("colors.{other}"),
                    message: format!("unknown palette key '{other}'"),
                }]))
            }
        }
    }
    Ok(palette)
}

fn resolve_palette(
    spec: &ThemeSpec,
    provider: &ThemeProvider,
    depth: usize,
    warnings: &mut Vec<String>,
) -> Result<ResolvedPalette, ThemeError> {
    let base = match spec.base.as_str() {
        BREEZE_LIGHT_BASE => builtin_base_palette(BreezeVariant::Light),
        BREEZE_DARK_BASE => builtin_base_palette(BreezeVariant::Dark),
        BREEZE_LIGHT_ID => builtin_palette(BreezeVariant::Light),
        BREEZE_DARK_ID => builtin_palette(BreezeVariant::Dark),
        other => {
            if depth < 2 && spec.id != other {
                if let Some(base_spec) = provider.get(other) {
                    let (base_pal, nested) = {
                        let mut nested_warn = Vec::new();
                        let pal = resolve_palette(&base_spec, provider, depth + 1, &mut nested_warn)?;
                        (pal, nested_warn)
                    };
                    warnings.extend(nested);
                    base_pal
                } else {
                    warnings.push(format!(
                        "unknown base '{}' for theme '{}'; inheriting breeze-light palette",
                        other, spec.id
                    ));
                    builtin_base_palette(BreezeVariant::Light)
                }
            } else {
                warnings.push(format!(
                    "cyclic or too-deep base '{}' for theme '{}'; inheriting breeze-light palette",
                    other, spec.id
                ));
                builtin_base_palette(BreezeVariant::Light)
            }
        }
    };
    palette_from_overrides(&base, &spec.colors)
}

fn apply_system_accent(palette: &mut ResolvedPalette, accent: Color) {
    palette.accent = accent;
    palette.selection_background = accent;
    palette.selection_foreground = readable_foreground(accent);
    palette.highlight = accent;
}

fn resolve_spec_with_provider(
    spec: &ThemeSpec,
    provider: &ThemeProvider,
    system: &SystemThemeInfo,
) -> Result<ResolvedTheme, ThemeError> {
    validate_theme(spec)?;
    let mut warnings = Vec::new();
    let mut palette = resolve_palette(spec, provider, 0, &mut warnings)?;
    if let Some(accent) = system.accent {
        apply_system_accent(&mut palette, accent);
    }
    let glow = GlowParams::new(&spec.glow, spec.reduce_motion, palette.highlight);
    Ok(ResolvedTheme {
        spec: spec.clone(),
        palette,
        glow,
        reduce_motion: spec.reduce_motion,
        font: spec.font.clone(),
        source: String::new(),
        fallback_reason: None,
        warnings,
    })
}

fn fallback_builtin(variant: BreezeVariant, detected: BreezeVariant) -> ResolvedTheme {
    let id = variant.theme_id();
    let toml = match variant {
        BreezeVariant::Light => BREEZE_LIGHT_TOML,
        BreezeVariant::Dark => BREEZE_DARK_TOML,
    };
    let spec = ThemeSpec::from_toml_str(toml)
        .unwrap_or_else(|e| panic!("embedded fallback theme {id} must be valid: {e}"));
    let palette = builtin_palette(variant);
    let glow = GlowParams::new(&spec.glow, spec.reduce_motion, palette.highlight);
    let _ = detected;
    ResolvedTheme {
        spec: spec.clone(),
        palette,
        glow,
        reduce_motion: spec.reduce_motion,
        font: spec.font.clone(),
        source: "fallback".to_string(),
        fallback_reason: None,
        warnings: Vec::new(),
    }
}

fn make_fallback(
    detected_variant: BreezeVariant,
    code: &str,
    message: String,
    mut warnings: Vec<String>,
) -> (ResolvedTheme, FallbackReason) {
    let variant = if detected_variant == BreezeVariant::Dark {
        BreezeVariant::Dark
    } else {
        BreezeVariant::Light
    };
    let mut resolved = fallback_builtin(variant, detected_variant);
    warnings.push(format!("fallback ({code}): {message}"));
    let reason = FallbackReason::new(code, message);
    resolved.fallback_reason = Some(reason.clone());
    resolved.warnings = warnings;
    resolved.source = "fallback".to_string();
    (resolved, reason)
}

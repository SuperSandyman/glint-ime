//! glint-theme — declarative IME themes (W5).
//!
//! Scope:
//! - `ThemeSpec` parsed from TOML with validation (Breeze Light/Dark built-ins
//!   plus optional user theme packs under `$XDG_DATA_HOME/glint-ime/themes/*.toml`);
//! - `ThemeProvider` for built-ins and runtime pack discovery (no rebuild needed);
//! - `ThemeManager` for `select("auto" | id)`, `resolve()`, `validate(spec)` and
//!   safe fallback to Breeze when a theme is missing, invalid or corrupt;
//! - system Breeze Light/Dark + accent detection (`kdeglobals`, env overrides)
//!   with fallback to built-in presets when unavailable;
//! - low-intensity 120–180 ms Glint glow parameters, `can_animate(motion_reduced)`
//!   and an idle-stop animation controller;
//! - deterministic, atomic export of the selected theme to Fcitx5 classicui
//!   (`theme.conf` plus a re-parseable `glint-theme.toml`).
//!
//! Theme data only affects presentation. Nothing in this crate accepts,
//! returns or mutates input state, candidate ranking or key handling.

pub mod color;
pub mod export;
pub mod glow;
pub mod manager;
pub mod provider;
pub mod spec;
pub mod system;

pub use color::{contrast_ratio, readable_foreground, Color, ColorError};
pub use export::{
    export_fcitx5_classicui, fcitx5_classicui_theme_dir, render_glint_theme_toml,
    render_theme_conf, sha256_hex, ExportReport, EXPORT_GLINT_TOML, EXPORT_THEME_CONF,
};
pub use glow::{GlintAnimation, GlowFrame, GlowParams, PresentationMode};
pub use manager::{
    FallbackReason, ResolvedPalette, ResolvedTheme, SelectionOutcome, ThemeManager, ThemeSelection,
};
pub use provider::{
    ThemeCatalog, ThemeCatalogEntry, ThemeProvider, ThemeSource, ThemeWarning, BREEZE_DARK_BASE,
    BREEZE_DARK_ID, BREEZE_DARK_TOML, BREEZE_LIGHT_BASE, BREEZE_LIGHT_ID, BREEZE_LIGHT_TOML,
};
pub use spec::{
    is_safe_identifier, load_theme_file, validate_theme, FontSpec, GlowSpec, ThemeError,
    ThemePaletteMap, ThemeSpec, ValidationIssue, ALLOWED_COLOR_KEYS, CORE_COLOR_KEYS,
    DEFAULT_GLOW_DURATION_MS, DEFAULT_GLOW_INTENSITY, MAX_GLOW_DURATION_MS, MAX_GLOW_INTENSITY,
    MIN_GLOW_DURATION_MS, THEME_SCHEMA_VERSION,
};
pub use system::{parse_color_value, BreezeVariant, SystemThemeInfo, SystemThemeSource};

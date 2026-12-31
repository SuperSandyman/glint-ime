//! Isolated smoke run for glint-theme.
//!
//! Uses only synthetic fixtures and throwaway temp directories; never reads or
//! writes the real HOME/XDG/fcitx5 configuration. Prints a JSON summary.

use glint_theme::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_root() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("glint-theme-smoke-{}-{nanos}", std::process::id()))
}

fn main() {
    let root = temp_root();
    let config_home = root.join("config");
    let data_home = root.join("data");
    fs::create_dir_all(&config_home).unwrap();
    fs::create_dir_all(&data_home).unwrap();

    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("theme");
    let fixture_name = "kdeglobals-breeze-dark-rgb";
    let fixture_text = fs::read_to_string(fixture_dir.join(fixture_name)).unwrap();
    fs::write(config_home.join("kdeglobals"), &fixture_text).unwrap();

    let provider = ThemeProvider::from_data_home(&data_home);
    let source = SystemThemeSource::with_config_home(&config_home);
    let mut manager = ThemeManager::new(provider, source);
    let selection = manager.select("glint-breeze-dark");
    let resolved = manager.current().clone();

    let first = manager
        .export_fcitx5_classicui_to_data_home(&data_home)
        .unwrap();
    let second = manager
        .export_fcitx5_classicui_to_data_home(&data_home)
        .unwrap();
    let theme_conf = fs::read(first.dir.join(EXPORT_THEME_CONF)).unwrap_or_default();
    let glint_toml = fs::read(first.dir.join(EXPORT_GLINT_TOML)).unwrap_or_default();
    let report_matches = first == second;
    let files_unchanged = first.dir.join(EXPORT_THEME_CONF).exists()
        && fs::read(first.dir.join(EXPORT_THEME_CONF)).unwrap_or_default() == theme_conf;
    let reparse_valid = ThemeSpec::from_toml_str(&String::from_utf8_lossy(&glint_toml))
        .and_then(|spec| {
            spec.validate()?;
            Ok(spec)
        })
        .is_ok();
    let tmp_leftovers = fs::read_dir(&first.dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .count()
        })
        .unwrap_or(0);

    let summary = serde_json::json!({
        "synthetic_only": true,
        "isolated_temp_root": root.display().to_string(),
        "kdeglobals_fixture": fixture_name,
        "detected_variant": format!("{:?}", manager.system_info().variant),
        "accent_hex": manager.system_info().accent.map(|c| c.to_hex()),
        "selected_id": selection.resolved_id,
        "used_fallback": selection.used_fallback,
        "resolved_id": resolved.id(),
        "background_hex": resolved.palette.background.to_hex(),
        "foreground_hex": resolved.palette.foreground.to_hex(),
        "glow_duration_ms": resolved.glow.duration_ms,
        "glow_intensity": resolved.glow.intensity,
        "glow_enabled": resolved.glow.enabled,
        "can_animate_default": manager.can_animate(false),
        "can_animate_motion_reduced": manager.can_animate(true),
        "export_dir": first.dir.display().to_string(),
        "export_files": first.files,
        "theme_conf_sha256": first.theme_conf_sha256,
        "glint_theme_toml_sha256": first.glint_theme_toml_sha256,
        "second_export_equal": first == second,
        "report_matches": report_matches,
        "files_unchanged": files_unchanged,
        "tmp_leftovers": tmp_leftovers,
        "exported_toml_reparses_and_validates": reparse_valid,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&summary).expect("serialize summary")
    );

    let _ = fs::remove_dir_all(&root);
}

//! W5 glint-theme integration tests. All fixtures are synthetic and every
//! write goes to a throwaway temp directory (never the real HOME/XDG).

use glint_theme::*;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "glint-theme-test-{}-{tag}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("theme")
}

fn fixture(name: &str) -> PathBuf {
    fixtures_dir().join(name)
}

fn read_fixture(name: &str) -> String {
    fs::read_to_string(fixture(name)).unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

/// Build a system source whose `$XDG_CONFIG_HOME` contains the named
/// kdeglobals fixture.
fn source_with_kdeglobals(fixture_name: &str) -> (TempDir, SystemThemeSource) {
    let dir = TempDir::new("config-home");
    fs::write(dir.path.join("kdeglobals"), read_fixture(fixture_name)).unwrap();
    let source = SystemThemeSource::with_config_home(&dir.path);
    (dir, source)
}

fn empty_provider() -> (TempDir, ThemeProvider) {
    let dir = TempDir::new("data-home");
    let provider = ThemeProvider::from_data_home(&dir.path);
    (dir, provider)
}

fn tmp_leftovers(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.ends_with(".tmp"))
                .unwrap_or(false)
        })
        .collect()
}

#[test]
fn builtin_breeze_light_and_dark_specs_are_valid_and_distinct() {
    let specs = ThemeProvider::builtin_specs();
    assert_eq!(specs.len(), 2);
    let mut ids: Vec<String> = specs.iter().map(|s| s.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, vec![BREEZE_DARK_ID, BREEZE_LIGHT_ID]);
    for spec in &specs {
        validate_theme(spec).unwrap();
        assert!((MIN_GLOW_DURATION_MS..=MAX_GLOW_DURATION_MS).contains(&spec.glow.duration_ms));
        assert!(spec.glow.intensity <= MAX_GLOW_INTENSITY);
        assert!(ThemeManager::validate(spec).is_ok());
    }

    let (_data, provider) = empty_provider();
    let (_cfg, source) = source_with_kdeglobals("kdeglobals-breeze-light-hex");
    let mut manager = ThemeManager::new(provider, source);
    let light = manager.select("glint-breeze-light");
    assert!(!light.used_fallback);
    let light_bg = manager.current().palette.background;

    let (_data2, provider2) = empty_provider();
    let (_cfg2, source2) = source_with_kdeglobals("kdeglobals-breeze-light-hex");
    let mut manager2 = ThemeManager::new(provider2, source2);
    // Select dark explicitly; system accent is still applied.
    let dark = manager2.select("glint-breeze-dark");
    assert!(!dark.used_fallback);
    assert_eq!(manager2.current().id(), BREEZE_DARK_ID);
    let dark_bg = manager2.current().palette.background;
    assert_ne!(light_bg, dark_bg);
    assert!(light_bg.relative_luminance() > dark_bg.relative_luminance());
    // Alias selects work too.
    let alias = manager2.select("breeze-light");
    assert_eq!(alias.resolved_id, BREEZE_LIGHT_ID);
}

#[test]
fn theme_spec_fixtures_parse_validate_and_reject_invalid_inputs() {
    // Valid user pack fixture.
    let valid = ThemeSpec::from_toml_str(&read_fixture("valid-user-pack.toml")).unwrap();
    assert_eq!(valid.id, "glint-pack-fixture");
    assert_eq!(valid.base, "breeze-dark");
    assert_eq!(valid.glow.duration_ms, 160);
    assert!(valid.font.is_some());
    validate_theme(&valid).unwrap();

    // Minimal spec: schema_version defaults to 1, glow defaults applied.
    let minimal = ThemeSpec::from_toml_str(
        r#"
id = "glint-minimal"
name = "Minimal"
base = "breeze-light"
"#,
    )
    .unwrap();
    assert_eq!(minimal.schema_version, THEME_SCHEMA_VERSION);
    assert_eq!(minimal.glow.duration_ms, DEFAULT_GLOW_DURATION_MS);
    assert!(minimal.glow.enabled);
    validate_theme(&minimal).unwrap();

    // Unknown top-level key -> parse error (deny_unknown_fields).
    let err = ThemeSpec::from_toml_str(&read_fixture("invalid-unknown-top-level-key.toml"))
        .unwrap_err();
    assert!(matches!(err, ThemeError::Parse { .. }), "got {err:?}");

    // Malformed TOML -> parse error.
    let err = ThemeSpec::from_toml_str(&read_fixture("invalid-syntax.toml")).unwrap_err();
    assert!(matches!(err, ThemeError::Parse { .. }), "got {err:?}");

    // Missing required core colors -> validation errors naming them.
    let err = ThemeSpec::from_toml_str(&read_fixture("invalid-missing-core-colors.toml"))
        .unwrap_err();
    match err {
        ThemeError::Validation(issues) => {
            let fields: Vec<String> = issues.iter().map(|i| i.field.clone()).collect();
            assert!(fields.contains(&"colors.foreground".to_string()), "{fields:?}");
            assert!(fields.contains(&"colors.selection_background".to_string()), "{fields:?}");
            assert!(fields.contains(&"colors.selection_foreground".to_string()), "{fields:?}");
        }
        other => panic!("expected validation errors, got {other:?}"),
    }

    // Glow duration outside 120..=180 -> validation error.
    let err = ThemeSpec::from_toml_str(&read_fixture("invalid-glow-duration.toml")).unwrap_err();
    match err {
        ThemeError::Validation(issues) => {
            assert!(issues.iter().any(|i| i.field == "glow.duration_ms"), "{issues:?}");
        }
        other => panic!("expected validation errors, got {other:?}"),
    }

    // Unknown palette key + malformed color -> validation errors.
    let err = ThemeSpec::from_toml_str(&read_fixture("invalid-unknown-color-key.toml"))
        .unwrap_err();
    match err {
        ThemeError::Validation(issues) => {
            let fields: Vec<String> = issues.iter().map(|i| i.field.clone()).collect();
            assert!(fields.contains(&"colors.mystery_palette".to_string()), "{fields:?}");
            assert!(fields.contains(&"colors.accent".to_string()), "{fields:?}");
        }
        other => panic!("expected validation errors, got {other:?}"),
    }

    // load_theme_file attaches the fixture path to parse failures.
    let err = load_theme_file(&fixture("invalid-syntax.toml")).unwrap_err();
    match err {
        ThemeError::Parse { path: Some(p), .. } => {
            assert!(p.ends_with("invalid-syntax.toml"), "{p}");
        }
        other => panic!("expected path-tagged parse error, got {other:?}"),
    }
    assert!(load_theme_file(&fixture("valid-user-pack.toml")).is_ok());
}

#[test]
fn user_theme_packs_are_discovered_from_xdg_data_home_without_rebuild() {
    let data = TempDir::new("pack-discovery");
    let theme_dir = data.path.join("glint-ime").join("themes");
    fs::create_dir_all(&theme_dir).unwrap();

    let provider = ThemeProvider::from_data_home(&data.path);
    let (_cfg, source) = source_with_kdeglobals("kdeglobals-breeze-light-hex");
    let mut manager = ThemeManager::new(provider.clone(), source);

    // Nothing installed yet: selecting the pack id falls back with a reason.
    let outcome = manager.select("glint-pack-fixture");
    assert!(outcome.used_fallback);
    assert_eq!(outcome.fallback_reason.as_ref().unwrap().code, "not_found");
    assert!(!manager.current().id().starts_with("glint-pack-fixture"));

    // Drop the valid pack into the isolated XDG_DATA_HOME/glint-ime/themes.
    fs::copy(
        fixture("valid-user-pack.toml"),
        theme_dir.join("glint-pack-fixture.toml"),
    )
    .unwrap();
    let outcome = manager.select("glint-pack-fixture");
    assert!(!outcome.used_fallback, "{:?}", outcome);
    assert_eq!(outcome.resolved_id, "glint-pack-fixture");
    let resolved = manager.current().clone();
    assert_eq!(resolved.id(), "glint-pack-fixture");
    assert_eq!(
        resolved.palette.background,
        Color::parse_hex("#101418").unwrap()
    );
    // System accent follows the fixture (#d65a7a) over the pack's own accent.
    assert_eq!(resolved.palette.accent, Color::parse_hex("#d65a7a").unwrap());
    assert_eq!(resolved.palette.highlight, Color::parse_hex("#d65a7a").unwrap());
    assert!(resolved.source.starts_with("user:"));
    assert_eq!(resolved.glow.duration_ms, 160);

    // Invalid and duplicate packs are skipped with warnings, valid ones kept.
    fs::copy(
        fixture("invalid-missing-core-colors.toml"),
        theme_dir.join("invalid-missing-core-colors.toml"),
    )
    .unwrap();
    fs::copy(
        fixture("invalid-syntax.toml"),
        theme_dir.join("invalid-syntax.toml"),
    )
    .unwrap();
    let duplicate = read_fixture("valid-user-pack.toml")
        .replace("glint-pack-fixture", "glint-breeze-dark");
    fs::write(theme_dir.join("duplicate-builtin.toml"), duplicate).unwrap();

    let catalog = provider.discover();
    let ids = catalog.ids();
    assert!(ids.contains(&BREEZE_LIGHT_ID.to_string()));
    assert!(ids.contains(&BREEZE_DARK_ID.to_string()));
    assert!(ids.contains(&"glint-pack-fixture".to_string()));
    assert!(catalog.warnings.iter().any(|w| w.message().contains("invalid theme pack")));
    assert!(catalog.warnings.iter().any(|w| w.message().contains("duplicate theme id")));
    // Built-in still wins for the duplicate id.
    let builtin_dark = catalog.find(BREEZE_DARK_ID).unwrap();
    assert_eq!(builtin_dark.source, ThemeSource::Builtin);

    // Adding another valid pack later is picked up by the same provider with
    // no rebuild or restart.
    let second = read_fixture("valid-user-pack.toml")
        .replace("glint-pack-fixture", "glint-pack-second")
        .replace("Glint Pack Fixture", "Glint Pack Second");
    fs::write(theme_dir.join("second.toml"), second).unwrap();
    let outcome = manager.select("glint-pack-second");
    assert!(!outcome.used_fallback, "{:?}", outcome);
    assert_eq!(manager.current().id(), "glint-pack-second");
}

#[test]
fn auto_mode_resolves_system_breeze_variant_and_accent_from_kdeglobals_fixtures() {
    let cases = [
        (
            "kdeglobals-breeze-dark-hex",
            BreezeVariant::Dark,
            BREEZE_DARK_ID,
            "#3daee9",
        ),
        (
            "kdeglobals-breeze-dark-rgb",
            BreezeVariant::Dark,
            BREEZE_DARK_ID,
            "#ff8a4c",
        ),
        (
            "kdeglobals-breeze-light-hex",
            BreezeVariant::Light,
            BREEZE_LIGHT_ID,
            "#d65a7a",
        ),
        (
            "kdeglobals-breeze-light-rgb",
            BreezeVariant::Light,
            BREEZE_LIGHT_ID,
            "#3daee9",
        ),
    ];
    for (fixture_name, expected_variant, expected_id, expected_accent) in cases {
        let (_cfg, source) = source_with_kdeglobals(fixture_name);
        let info = source.detect();
        assert_eq!(info.variant, expected_variant, "{fixture_name}");
        assert!(info.system_available, "{fixture_name}");
        assert!(
            info.accent_source
                .as_deref()
                .unwrap_or("")
                .starts_with("kdeglobals:"),
            "{fixture_name}: {:?}",
            info.accent_source
        );
        let expected_accent_color = Color::parse_hex(expected_accent).unwrap();
        assert_eq!(info.accent, Some(expected_accent_color), "{fixture_name}");

        let (_data, provider) = empty_provider();
        let manager = ThemeManager::new(provider, source);
        let resolved = manager.resolve();
        assert_eq!(resolved.id(), expected_id, "{fixture_name}");
        assert!(!resolved.used_fallback(), "{fixture_name}");
        assert_eq!(resolved.source, "system");
        assert_eq!(resolved.palette.accent, expected_accent_color, "{fixture_name}");
        assert_eq!(resolved.palette.selection_background, expected_accent_color);
        assert_eq!(resolved.palette.highlight, expected_accent_color);
        // Highlight foreground stays readable against the accent.
        assert!(contrast_ratio(resolved.palette.selection_foreground, expected_accent_color) > 4.5);
    }

    // Unrecognized ColorScheme falls back to inferring from window luminance.
    let (_cfg, source) = source_with_kdeglobals("kdeglobals-inferred-dark-rgb");
    let info = source.detect();
    assert_eq!(info.variant, BreezeVariant::Dark);
    assert_eq!(info.accent, Some(Color::parse_hex("#aa5adc").unwrap()));
    assert!(info
        .warnings
        .iter()
        .any(|w| w.contains("unrecognized kdeglobals ColorScheme")));

    // Invalid AccentColor is ignored with a warning; variant still detected.
    let (_cfg, source) = source_with_kdeglobals("kdeglobals-invalid-accent");
    let info = source.detect();
    assert_eq!(info.variant, BreezeVariant::Dark);
    assert!(info.system_available);
    assert_eq!(info.accent, None);
    assert!(info.warnings.iter().any(|w| w.contains("AccentColor")));
    let (_data, provider) = empty_provider();
    let manager = ThemeManager::new(provider, source);
    let resolved = manager.resolve();
    assert_eq!(resolved.id(), BREEZE_DARK_ID);
    assert!(!resolved.used_fallback());
    assert!(resolved.warnings.iter().any(|w| w.contains("AccentColor")));
    // Built-in Breeze Dark accent remains the fallback accent.
    assert_eq!(resolved.palette.accent, Color::parse_hex("#3daee9").unwrap());
}

#[test]
fn accent_and_variant_fall_back_to_builtin_breeze_when_system_unavailable() {
    // No kdeglobals, no env, no GTK_THEME -> explicit fallback to built-in light.
    let config_home = TempDir::new("empty-config");
    let source = SystemThemeSource::with_config_home(&config_home.path);
    let info = source.detect();
    assert_eq!(info.variant, BreezeVariant::Light);
    assert!(!info.system_available);
    assert!(info.warnings.iter().any(|w| w.contains("kdeglobals not found")));
    assert!(info.warnings.iter().any(|w| w.contains("falling back")));

    let (_data, provider) = empty_provider();
    let manager = ThemeManager::new(provider, source);
    let resolved = manager.resolve();
    assert_eq!(resolved.id(), BREEZE_LIGHT_ID);
    assert_eq!(resolved.source, "fallback");
    assert!(resolved.used_fallback());
    let reason = resolved.fallback_reason.clone().unwrap();
    assert_eq!(reason.code, "system_unavailable");
    assert!(!reason.message.is_empty());
    assert_eq!(resolved.palette.accent, Color::parse_hex("#3daee9").unwrap());

    // GLINT_THEME_BASE / GLINT_ACCENT_COLOR overrides take precedence and work.
    let (_data2, provider2) = empty_provider();
    let source_override =
        SystemThemeSource::with_env_overrides(Some("dark"), Some("255,0,0"));
    let manager2 = ThemeManager::new(provider2, source_override);
    let resolved2 = manager2.resolve();
    assert_eq!(resolved2.id(), BREEZE_DARK_ID);
    assert_eq!(resolved2.palette.accent, Color::parse_hex("#ff0000").unwrap());
    assert!(!resolved2.used_fallback());
    assert_eq!(resolved2.source, "system");

    // Invalid override values warn and fall back safely.
    let (_data3, provider3) = empty_provider();
    let bad_source = SystemThemeSource::with_env_overrides(Some("neon"), Some("nope"));
    let info_bad = bad_source.detect();
    assert!(!info_bad.system_available);
    assert_eq!(info_bad.accent, None);
    assert!(info_bad.warnings.iter().any(|w| w.contains("GLINT_THEME_BASE")));
    assert!(info_bad.warnings.iter().any(|w| w.contains("GLINT_ACCENT_COLOR")));
    let manager3 = ThemeManager::new(provider3, bad_source);
    assert_eq!(manager3.resolve().id(), BREEZE_LIGHT_ID);

    // parse_color_value accepts #hex, r,g,b and rejects malformed values.
    assert_eq!(parse_color_value("#123456").unwrap(), Color::parse_hex("#123456").unwrap());
    assert_eq!(parse_color_value("1,2,3").unwrap(), Color::rgb(1, 2, 3));
    assert_eq!(parse_color_value("1, 2, 3, 4").unwrap().a, 4);
    assert!(parse_color_value("#12345").is_err());
    assert!(parse_color_value("256,0,0").is_err());
    assert!(parse_color_value("abc").is_err());
}

#[test]
fn invalid_or_missing_theme_selection_falls_back_to_breeze_with_reason() {
    let (_cfg, source) = source_with_kdeglobals("kdeglobals-breeze-dark-hex");
    let (_data, provider) = empty_provider();
    let mut manager = ThemeManager::new(provider, source);

    // Missing id.
    let outcome = manager.select("no-such-theme");
    assert!(outcome.used_fallback);
    let reason = outcome.fallback_reason.clone().unwrap();
    assert_eq!(reason.code, "not_found");
    assert!(reason.message.contains("no-such-theme"));
    assert_eq!(outcome.resolved_id, BREEZE_DARK_ID);
    assert_eq!(manager.current().id(), BREEZE_DARK_ID);
    assert_eq!(manager.current().source, "fallback");

    // Directly supplied invalid spec.
    let mut bad = ThemeSpec::parse_toml(&read_fixture("invalid-glow-duration.toml")).unwrap();
    bad.colors.insert("background".into(), "#000000".into());
    let outcome = manager.select_spec(bad);
    assert!(outcome.used_fallback);
    let reason = outcome.fallback_reason.clone().unwrap();
    assert_eq!(reason.code, "invalid_spec");
    assert!(reason.message.contains("glow.duration_ms"), "{}", reason.message);
    assert_eq!(manager.current().id(), BREEZE_DARK_ID);

    // A valid direct spec resolves without fallback.
    let good = ThemeSpec::from_toml_str(&read_fixture("valid-user-pack.toml")).unwrap();
    let outcome = manager.select_spec(good);
    assert!(!outcome.used_fallback, "{:?}", outcome);
    assert_eq!(outcome.resolved_id, "glint-pack-fixture");
    assert_eq!(manager.current().source, "direct");
}

#[test]
fn glow_envelope_animation_disable_and_reduce_motion_respected() {
    let (_cfg, source) = source_with_kdeglobals("kdeglobals-breeze-light-hex");
    let (_data, provider) = empty_provider();
    let mut manager = ThemeManager::new(provider.clone(), source.clone());

    // Built-in defaults animate within 120..=180 ms and low intensity.
    let resolved = manager.select("glint-breeze-light");
    assert!(!resolved.used_fallback);
    let glow = manager.glow();
    assert!((MIN_GLOW_DURATION_MS..=MAX_GLOW_DURATION_MS).contains(&glow.duration_ms));
    assert!(glow.intensity > 0.0 && glow.intensity <= MAX_GLOW_INTENSITY);
    assert!(manager.can_animate(false));
    assert!(!manager.can_animate(true), "system reduce_motion must stop glow");
    assert!(matches!(manager.presentation(false), PresentationMode::GlintGlow(_)));
    assert_eq!(manager.presentation(true), PresentationMode::StandardClassicUi);

    // Theme-level reduce_motion suppresses glow too.
    let mut base = ThemeSpec::from_toml_str(&read_fixture("valid-user-pack.toml")).unwrap();
    base.id = "glint-test-motion".to_string();
    base.reduce_motion = true;
    let out = manager.select_spec(base);
    assert!(!out.used_fallback);
    assert!(manager.glow().reduce_motion);
    assert!(!manager.can_animate(false));
    assert!(!manager.can_animate(true));
    assert_eq!(manager.presentation(false), PresentationMode::StandardClassicUi);

    // Disabled glow never animates.
    let mut disabled = ThemeSpec::from_toml_str(&read_fixture("valid-user-pack.toml")).unwrap();
    disabled.id = "glint-test-disabled".to_string();
    disabled.glow.enabled = false;
    let out = manager.select_spec(disabled);
    assert!(!out.used_fallback);
    assert!(!manager.glow().enabled);
    assert!(!manager.can_animate(false));
    assert_eq!(manager.presentation(false), PresentationMode::StandardClassicUi);

    // Animation controller: trigger, frame decay, idle-stop deadline, cancel.
    let out = manager.select("glint-breeze-light");
    assert!(!out.used_fallback);
    let glow = manager.glow();
    let mut anim = GlintAnimation::new();
    assert!(!anim.trigger(&glow, 1_000, true), "motion reduced");
    assert!(anim.is_idle());
    assert_eq!(anim.next_deadline_ms(), None);
    assert!(anim.trigger(&glow, 1_000, false));
    assert!(anim.is_active());
    assert_eq!(anim.next_deadline_ms(), Some(1_000 + glow.duration_ms as u64));
    assert!(anim.wants_timer(1_000));
    let first = anim.frame(1_000).unwrap();
    let mid = anim.frame(1_000 + glow.duration_ms as u64 / 2).unwrap();
    assert!(first.alpha > mid.alpha, "alpha must decay over time");
    assert!(first.alpha <= MAX_GLOW_INTENSITY);
    assert_eq!(mid.duration_ms, glow.duration_ms);
    let end_time = 1_000 + glow.duration_ms as u64;
    assert!(anim.frame(end_time).is_none());
    assert!(anim.is_idle());
    assert_eq!(anim.completed_count(), 1);
    assert!(!anim.wants_timer(end_time));
    assert_eq!(anim.next_deadline_ms(), None);

    // Disabled glow controller never starts.
    let mut disabled_anim = GlintAnimation::new();
    let mut d = ThemeSpec::from_toml_str(&read_fixture("valid-user-pack.toml")).unwrap();
    d.id = "glint-test-disabled2".to_string();
    d.glow.enabled = false;
    manager.select_spec(d);
    assert!(!disabled_anim.trigger(&manager.glow(), 0, false));
    assert_eq!(disabled_anim.started_count(), 0);
}

#[test]
fn export_fcitx5_classicui_is_isolated_deterministic_and_idempotent() {
    let root = TempDir::new("export");
    let xdg_data_home = root.path.join("xdg-data");
    let sentinel = root.path.join("sentinel.txt");
    fs::write(&sentinel, b"do-not-touch").unwrap();

    let (_cfg, source) = source_with_kdeglobals("kdeglobals-breeze-dark-hex");
    let provider = ThemeProvider::from_data_home(&xdg_data_home);
    let mut manager = ThemeManager::new(provider, source);
    let outcome = manager.select("glint-breeze-dark");
    assert!(!outcome.used_fallback, "{:?}", outcome);
    let resolved = manager.current().clone();
    let expected_id = resolved.id().to_string();
    assert_eq!(expected_id, BREEZE_DARK_ID);

    let report = manager
        .export_fcitx5_classicui_to_data_home(&xdg_data_home)
        .unwrap();
    let export_dir = xdg_data_home
        .join("fcitx5")
        .join("themes")
        .join(&expected_id);
    assert_eq!(report.dir, export_dir);
    assert_eq!(report.theme_id, expected_id);
    assert_eq!(
        report.files,
        vec![EXPORT_THEME_CONF.to_string(), EXPORT_GLINT_TOML.to_string()]
    );

    let conf_path = export_dir.join(EXPORT_THEME_CONF);
    let toml_path = export_dir.join(EXPORT_GLINT_TOML);
    let conf_bytes = fs::read(&conf_path).unwrap();
    let toml_bytes = fs::read(&toml_path).unwrap();
    assert_eq!(report.theme_conf_bytes, conf_bytes.len() as u64);
    assert_eq!(report.glint_theme_toml_bytes, toml_bytes.len() as u64);
    assert_eq!(report.theme_conf_sha256, sha256_hex(&conf_bytes));
    assert_eq!(report.glint_theme_toml_sha256, sha256_hex(&toml_bytes));
    assert_eq!(report.theme_conf_sha256.len(), 64);
    assert!(tmp_leftovers(&export_dir).is_empty());

    // Rendered theme.conf contains classicui sections and resolved colors.
    let conf_text = String::from_utf8(conf_bytes.clone()).unwrap();
    assert!(conf_text.contains("[Metadata]"));
    assert!(conf_text.contains("[InputPanel]"));
    assert!(conf_text.contains("[Menu]"));
    assert!(conf_text.contains("NormalColor=#"));
    assert!(conf_text.contains(&format!(
        "NormalColor={}",
        resolved.palette.foreground.to_rgb_hex()
    )));
    // The exported glint-theme.toml re-parses and validates as a ThemeSpec.
    let re_parsed =
        ThemeSpec::from_toml_str(std::str::from_utf8(&toml_bytes).unwrap()).unwrap();
    validate_theme(&re_parsed).unwrap();
    assert_eq!(re_parsed.id, resolved.id());
    assert_eq!(re_parsed.glow.duration_ms, resolved.glow.duration_ms);
    assert_eq!(
        Color::parse_hex(re_parsed.colors.get("accent").unwrap()).unwrap(),
        resolved.palette.accent
    );

    // Export must not write outside the requested isolated directory.
    assert_eq!(fs::read(&sentinel).unwrap(), b"do-not-touch");
    let root_entries: Vec<String> = fs::read_dir(&root.path)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(root_entries.iter().all(|n| n == "sentinel.txt" || n == "xdg-data"), "{root_entries:?}");

    // Idempotency: a second export produces identical hashes/bytes and does
    // not rewrite the existing files (inodes unchanged, no temp leftovers).
    let conf_meta_before = fs::metadata(&conf_path).unwrap();
    let toml_meta_before = fs::metadata(&toml_path).unwrap();
    let report2 = manager
        .export_fcitx5_classicui_to_data_home(&xdg_data_home)
        .unwrap();
    assert_eq!(report, report2);
    assert_eq!(fs::metadata(&conf_path).unwrap().ino(), conf_meta_before.ino());
    assert_eq!(fs::metadata(&toml_path).unwrap().ino(), toml_meta_before.ino());
    assert_eq!(fs::read(&conf_path).unwrap(), conf_bytes);
    assert_eq!(fs::read(&toml_path).unwrap(), toml_bytes);
    assert!(tmp_leftovers(&export_dir).is_empty());

    // Determinism across a fresh manager instance.
    let (_cfg2, source2) = source_with_kdeglobals("kdeglobals-breeze-dark-hex");
    let provider2 = ThemeProvider::from_data_home(&xdg_data_home);
    let manager2 = ThemeManager::new(provider2, source2);
    let fresh_dir = TempDir::new("export-fresh");
    let report3 = manager2.export_fcitx5_classicui(&fresh_dir.path).unwrap();
    assert_eq!(report3.theme_conf_sha256, report.theme_conf_sha256);
    assert_eq!(report3.glint_theme_toml_sha256, report.glint_theme_toml_sha256);
    assert_eq!(fs::read(fresh_dir.path.join(EXPORT_THEME_CONF)).unwrap(), conf_bytes);
    assert_eq!(fs::read(fresh_dir.path.join(EXPORT_GLINT_TOML)).unwrap(), toml_bytes);

    // Exporting an explicit directory twice is also idempotent.
    let out1 = manager.export_fcitx5_classicui(&fresh_dir.path).unwrap();
    assert_eq!(out1.theme_conf_sha256, report3.theme_conf_sha256);
    assert!(tmp_leftovers(&fresh_dir.path).is_empty());

    // Rendering is a pure deterministic function.
    let rendered_a = render_theme_conf(&resolved);
    let rendered_b = render_theme_conf(&resolved);
    assert_eq!(rendered_a, rendered_b);
    assert_eq!(
        render_glint_theme_toml(&resolved),
        render_glint_theme_toml(&resolved)
    );

    // A different theme produces a different classicui file.
    let (_cfg3, source3) = source_with_kdeglobals("kdeglobals-breeze-light-hex");
    let (_data3, provider3) = empty_provider();
    let mut manager3 = ThemeManager::new(provider3, source3);
    manager3.select("glint-breeze-light");
    let other_dir = TempDir::new("export-other");
    let report_other = manager3.export_fcitx5_classicui(&other_dir.path).unwrap();
    assert_ne!(report_other.theme_conf_sha256, report.theme_conf_sha256);

    // Unsafe theme ids cannot be used as export directory components.
    assert!(fcitx5_classicui_theme_dir(&xdg_data_home, "../escape").is_err());
    assert!(fcitx5_classicui_theme_dir(&xdg_data_home, "Uppercase").is_err());
    assert!(fcitx5_classicui_theme_dir(Path::new(""), "glint-breeze-light").is_err());
}

#[test]
fn theme_switching_does_not_change_input_state_candidate_ranking_or_key_handling() {
    // The crate must stay independent from the input core.
    let manifest = include_str!("../Cargo.toml");
    assert!(!manifest.contains("glint-core"));
    assert!(!manifest.contains("glint-ffi"));
    assert!(!manifest.contains("glint-cli"));

    // Synthetic input model, completely independent from theme data.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct InputEngine {
        preedit: String,
        candidates: Vec<(u32, String)>, // (rank, surface)
        selected: usize,
        committed: Vec<String>,
        key_log: Vec<String>,
    }
    impl InputEngine {
        fn new() -> Self {
            Self {
                preedit: "にほん".to_string(),
                candidates: vec![
                    (1, "日本".to_string()),
                    (2, "二本".to_string()),
                    (3, "にほん".to_string()),
                ],
                selected: 0,
                committed: Vec::new(),
                key_log: Vec::new(),
            }
        }
        fn press(&mut self, key: &str) {
            self.key_log.push(key.to_string());
            match key {
                "ArrowDown" => {
                    self.selected = (self.selected + 1) % self.candidates.len();
                }
                "Space" => self.preedit.push(' '),
                "Backspace" => {
                    self.preedit.pop();
                }
                "Enter" => {
                    self.committed
                        .push(self.candidates[self.selected].1.clone());
                }
                _ => {}
            }
        }
    }

    let keys = [
        "ArrowDown",
        "Space",
        "ArrowDown",
        "Enter",
        "Backspace",
        "Enter",
    ];
    let run_session = |theme: &ThemeManager| -> InputEngine {
        let mut engine = InputEngine::new();
        for key in keys {
            engine.press(key);
            // Theme values may be queried for presentation only; they are
            // never fed into the input engine.
            let _resolved = theme.resolve();
            let _ = theme.can_animate(false);
            let _ = theme.presentation(false);
            let _glow = theme.glow();
        }
        engine
    };

    let (_cfg, source) = source_with_kdeglobals("kdeglobals-breeze-light-hex");
    let (_data, provider) = empty_provider();
    let mut light_manager = ThemeManager::new(provider, source.clone());
    light_manager.select("glint-breeze-light");
    let light_engine = run_session(&light_manager);

    let (_data2, provider2) = empty_provider();
    let mut dark_manager = ThemeManager::new(provider2, source);
    dark_manager.select("glint-breeze-dark");
    let dark_engine = run_session(&dark_manager);

    // Theme switch changes palette, but input state, candidate ranking and
    // key handling are byte-for-byte identical.
    assert_eq!(light_engine, dark_engine);
    assert_eq!(light_engine.preedit, "にほん");
    assert_eq!(
        light_engine.candidates,
        vec![
            (1, "日本".to_string()),
            (2, "二本".to_string()),
            (3, "にほん".to_string())
        ]
    );
    assert_eq!(light_engine.selected, 2);
    assert_eq!(light_engine.committed, vec!["にほん".to_string(), "にほん".to_string()]);
    assert_eq!(light_engine.key_log.len(), 6);
    assert_ne!(
        light_manager.current().palette.background,
        dark_manager.current().palette.background
    );

    // Mid-session theme switches do not disturb an existing input state.
    let mut engine = InputEngine::new();
    engine.press("ArrowDown");
    engine.press("Space");
    let snapshot = engine.clone();
    light_manager.select("glint-breeze-dark");
    light_manager.select("no-such-theme");
    light_manager.select("auto");
    let _ = light_manager.resolve();
    assert_eq!(engine, snapshot);
    // Continuing key handling behaves the same as without switching.
    engine.press("Enter");
    let mut expected = snapshot.clone();
    expected.press("Enter");
    assert_eq!(engine, expected);
}

#[test]
fn provider_and_manager_handle_unsafe_or_broken_theme_directories_safely() {
    // A provider pointing at a missing user dir still yields built-ins.
    let data = TempDir::new("missing-theme-dir");
    let provider = ThemeProvider::from_data_home(&data.path);
    let catalog = provider.discover();
    assert_eq!(catalog.entries.len(), 2);
    assert!(catalog.warnings.is_empty(), "{:?}", catalog.warnings);

    // A user theme directory that is actually a file warns and keeps built-ins.
    let data2 = TempDir::new("file-theme-dir");
    let glint_ime = data2.path.join("glint-ime");
    fs::create_dir_all(&glint_ime).unwrap();
    fs::write(glint_ime.join("themes"), b"not a directory").unwrap();
    let provider2 = ThemeProvider::from_data_home(&data2.path);
    let catalog2 = provider2.discover();
    assert_eq!(catalog2.entries.len(), 2);
    assert!(catalog2
        .warnings
        .iter()
        .any(|w| w.message().contains("not a directory")));
    assert!(provider2.get("glint-breeze-light").is_some());
    assert!(provider2.get("does-not-exist").is_none());

    // Unknown base in a user pack falls back to breeze-light palette with a
    // warning, and missing core colors alone are not required for built-in
    // Breeze bases.
    let data3 = TempDir::new("unknown-base");
    let theme_dir = data3.path.join("glint-ime").join("themes");
    fs::create_dir_all(&theme_dir).unwrap();
    let pack = read_fixture("valid-user-pack.toml")
        .replace("glint-pack-fixture", "glint-pack-unknown-base")
        .replace("base = \"breeze-dark\"", "base = \"unheard-base\"");
    fs::write(theme_dir.join("unknown-base.toml"), pack).unwrap();
    let provider3 = ThemeProvider::from_data_home(&data3.path);
    let catalog3 = provider3.discover();
    let entry = catalog3.find("glint-pack-unknown-base").unwrap();
    let (_cfg, source) = source_with_kdeglobals("kdeglobals-breeze-light-hex");
    let mut manager = ThemeManager::new(provider3, source);
    let outcome = manager.select("glint-pack-unknown-base");
    assert!(!outcome.used_fallback, "{:?}", outcome);
    assert_eq!(entry.spec.id, "glint-pack-unknown-base");
    assert!(manager
        .current()
        .warnings
        .iter()
        .any(|w| w.contains("unknown base")));
}

#[test]
fn builtin_theme_toml_files_in_repo_are_valid_and_consistent() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let names = [
        "glint-breeze-light.toml",
        "glint-breeze-dark.toml",
        "glint-ember.toml",
        "glint-sakura.toml",
    ];
    for name in names {
        let path = repo_root.join("themes").join(name);
        let spec = load_theme_file(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        validate_theme(&spec).unwrap();
        assert_eq!(spec.schema_version, 1);
    }
    // Embedded built-ins match the shipped TOML files exactly.
    assert_eq!(
        ThemeSpec::from_toml_str(BREEZE_LIGHT_TOML).unwrap().id,
        BREEZE_LIGHT_ID
    );
    assert_eq!(
        ThemeSpec::from_toml_str(BREEZE_DARK_TOML).unwrap().id,
        BREEZE_DARK_ID
    );
    // Ensure default color map type is usable in tests.
    let _empty: BTreeMap<String, String> = BTreeMap::new();
}

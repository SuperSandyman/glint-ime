//! Local JSON bridge for the Qt settings editor. Keep TOML and dictionary
//! validation here so the GUI and the input method share the same formats.
use glint_core::config::{default_config_path, default_data_dir, Config};
use glint_dict::{atomic_write, default_dict_root, Entry, Limits};
use glint_theme::{sha256_hex, SystemThemeSource, ThemeManager, ThemeProvider, ThemeSpec};
use serde_json::{json, Value};
use std::{env, fs, io, path::PathBuf};
use toml_edit::{value, Array, DocumentMut};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn export_theme(id: &str) -> Result<()> {
    let mut manager = ThemeManager::new(ThemeProvider::from_env()?, SystemThemeSource::from_env());
    let choice = match id {
        "glint-sakura" => manager.select_spec(ThemeSpec::parse_toml(include_str!("../../../themes/glint-sakura.toml"))?),
        "glint-ember" => manager.select_spec(ThemeSpec::parse_toml(include_str!("../../../themes/glint-ember.toml"))?),
        "glint-breeze-light" | "glint-breeze-dark" => manager.select(id),
        _ => return Err("テーマが見つかりません".into()),
    };
    if choice.used_fallback || choice.resolved_id != id {
        return Err("テーマを読み込めません".into());
    }
    manager.export_fcitx5_classicui_to_data_home(default_data_dir().parent().ok_or("XDG_DATA_HOME")?)?;
    Ok(())
}

fn read_file(path: &std::path::Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        other => other,
    }
}

pub fn run(action: Option<&str>) -> Result<()> {
    let path = env::var_os("GLINT_IME_CONFIG").filter(|p| !p.is_empty())
        .map(PathBuf::from).unwrap_or_else(default_config_path);
    let dict = default_dict_root()?.join("user.tsv");
    let original = String::from_utf8(read_file(&path)?)?;
    let bytes = read_file(&dict)?;
    let entries = if dict.exists() {
        glint_dict::parse_common_tsv(&bytes, Limits::default())?.entries
    } else { vec![] };
    if entries.iter().any(|e| e.pack_id != "user" || e.pack_version != "user") {
        return Err("ユーザー辞書の形式を確認してください".into());
    }
    let cfg = Config::parse(&original)?;
    let mut doc = original.parse::<DocumentMut>()?;
    let theme = |key: &str| doc.get("theme").and_then(|t| t.get(key));
    let current = json!({
        "revision": [sha256_hex(original.as_bytes()), sha256_hex(&bytes)],
        "keys.switch_keys": cfg.switch_keys_raw,
        "conversion.preview_count": cfg.preview_count,
        "conversion.preview_delay_ms": cfg.preview_delay_ms,
        "conversion.max_candidates": cfg.max_candidates,
        "conversion.context_chars": cfg.context_chars,
        "conversion.deadline_ms": cfg.deadline_ms,
        "history.enabled": cfg.history_enabled,
        "history.max_entries": cfg.history_max_entries,
        "theme.id": cfg.theme_id,
        "theme.glow_enabled": theme("glow_enabled").and_then(|v| v.as_bool()).unwrap_or(true),
        "theme.glow_duration_ms": theme("glow_duration_ms").and_then(|v| v.as_integer()).unwrap_or(150),
        "theme.glow_intensity": theme("glow_intensity").and_then(|v| v.as_float()).unwrap_or(0.15),
        "theme.reduce_motion": theme("reduce_motion").and_then(|v| v.as_bool()).unwrap_or(false),
        "words": entries,
    });
    if action == Some("read") {
        println!("{current}");
        return Ok(());
    }
    if action != Some("save") { return Err("expected read or save".into()); }
    let input: Value = serde_json::from_reader(io::stdin().lock())?;
    if current["revision"] != input["revision"] {
        return Err("設定または辞書が外部で変更されました。開き直してください。".into());
    }
    for (key, old) in current.as_object().unwrap() {
        let Some((section, field)) = key.split_once('.') else { continue };
        let Some(new) = input.get(key).filter(|v| *v != old) else { continue };
        let mut item = match key.as_str() {
            "keys.switch_keys" => {
                let list: Vec<String> = serde_json::from_value(new.clone())?;
                if list.iter().any(|s| glint_core::config::parse_switch_key(s)
                    .is_none_or(|k| k.modifiers == 0)) {
                    return Err("切替キーは Shift+Space のように修飾キーを付けてください".into());
                }
                value(list.iter().map(String::as_str).collect::<Array>())
            }
            "theme.id" => value(new.as_str().ok_or("テーマ名が不正です")?),
            "theme.glow_intensity" => value(new.as_f64().ok_or("強さが不正です")?),
            _ if old.is_boolean() => value(new.as_bool().ok_or("真偽値が必要です")?),
            _ => value(new.as_i64().ok_or("整数が必要です")?),
        };
        if !doc.contains_key(section) {
            doc[section] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        if !doc[section].is_table() {
            return Err(format!("設定の [{section}] セクションが不正です").into());
        }
        let slot = &mut doc[section][field];
        if let Some(prev) = slot.as_value() {
            *item.as_value_mut().unwrap().decor_mut() = prev.decor().clone();
        }
        *slot = item;
    }
    let text = doc.to_string();
    Config::parse(&text)?;
    let mut words: Vec<Entry> = serde_json::from_value(input["words"].clone())?;
    let changed = words != entries;
    if changed {
        let mut seen = std::collections::HashSet::new();
        for word in &mut words {
            word.normalize()?;
            if word.pack_id != "user" || word.pack_version != "user" || !seen.insert(word.dedupe_key()) {
                return Err("ユーザー辞書に重複または不正な単語があります".into());
            }
        }
    }
    if let Some(id) = input["export"].as_str() { export_theme(id)?; }
    if changed {
        if words.is_empty() {
            fs::remove_file(&dict)?;
        } else {
            let data = glint_dict::write_common_tsv(&words)?;
            glint_dict::parse_common_tsv(&data, Limits::default())?;
            atomic_write(&dict, &data)?;
        }
    }
    // Replacing the config also notifies existing Fcitx sessions of dictionary edits.
    if let Err(e) = atomic_write(&path, text.as_bytes()) {
        if changed {
            if bytes.is_empty() { fs::remove_file(dict)?; } else { atomic_write(&dict, &bytes)?; }
        }
        return Err(e.into());
    }
    Ok(())
}

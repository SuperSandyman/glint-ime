//! Deterministic export of a resolved theme to Fcitx5 classicui.
//!
//! Layout written into the target directory:
//! - `theme.conf`: Fcitx5 classicui theme INI (Metadata / InputPanel / Menu…);
//! - `glint-theme.toml`: the resolved theme as a valid `ThemeSpec` (palette,
//!   glow parameters, motion flag, optional font), re-parseable without rebuild.
//!
//! Writes are atomic (temp file in the same directory → fsync → rename →
//! directory fsync) and idempotent: exporting the same resolved theme twice
//! produces byte-identical files and leaves no temporary files behind.

use crate::manager::ResolvedTheme;
use crate::spec::{is_safe_identifier, ThemeError};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// File name of the Fcitx5 classicui theme description.
pub const EXPORT_THEME_CONF: &str = "theme.conf";
/// File name of the resolved Glint theme spec written next to `theme.conf`.
pub const EXPORT_GLINT_TOML: &str = "glint-theme.toml";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Report of one classicui export operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    pub theme_id: String,
    pub theme_name: String,
    pub dir: PathBuf,
    pub files: Vec<String>,
    pub theme_conf_sha256: String,
    pub glint_theme_toml_sha256: String,
    pub theme_conf_bytes: u64,
    pub glint_theme_toml_bytes: u64,
    pub glow_duration_ms: u16,
    pub glow_enabled: bool,
    pub reduce_motion: bool,
}

/// `$XDG_DATA_HOME/fcitx5/themes/<theme-id>/` for a validated safe id.
pub fn fcitx5_classicui_theme_dir(
    xdg_data_home: &Path,
    theme_id: &str,
) -> Result<PathBuf, ThemeError> {
    if xdg_data_home.as_os_str().is_empty() {
        return Err(ThemeError::InvalidRequest(
            "xdg data home must not be empty".to_string(),
        ));
    }
    if !is_safe_identifier(theme_id) {
        return Err(ThemeError::InvalidRequest(format!(
            "theme id '{theme_id}' is not a safe directory component"
        )));
    }
    Ok(xdg_data_home
        .join("fcitx5")
        .join("themes")
        .join(theme_id))
}

/// Export `resolved` into the exact directory `dir` (`theme.conf` and
/// `glint-theme.toml`). Existing files are replaced atomically; identical
/// content is not rewritten, so repeated exports are idempotent.
pub fn export_fcitx5_classicui(
    resolved: &ResolvedTheme,
    dir: &Path,
) -> Result<ExportReport, ThemeError> {
    if dir.as_os_str().is_empty() {
        return Err(ThemeError::InvalidRequest(
            "export dir must not be empty".to_string(),
        ));
    }
    if !is_safe_identifier(resolved.id()) {
        return Err(ThemeError::Export(format!(
            "theme id '{}' is not a safe directory component",
            resolved.id()
        )));
    }

    let theme_conf = render_theme_conf(resolved);
    let glint_toml = render_glint_theme_toml(resolved);

    fs::create_dir_all(dir).map_err(|e| ThemeError::Io {
        path: Some(dir.display().to_string()),
        message: e.to_string(),
    })?;

    write_if_changed(dir, EXPORT_THEME_CONF, theme_conf.as_bytes())?;
    write_if_changed(dir, EXPORT_GLINT_TOML, glint_toml.as_bytes())?;

    Ok(ExportReport {
        theme_id: resolved.id().to_string(),
        theme_name: resolved.spec.name.clone(),
        dir: dir.to_path_buf(),
        files: vec![EXPORT_THEME_CONF.to_string(), EXPORT_GLINT_TOML.to_string()],
        theme_conf_sha256: sha256_hex(theme_conf.as_bytes()),
        glint_theme_toml_sha256: sha256_hex(glint_toml.as_bytes()),
        theme_conf_bytes: theme_conf.len() as u64,
        glint_theme_toml_bytes: glint_toml.len() as u64,
        glow_duration_ms: resolved.glow.duration_ms,
        glow_enabled: resolved.glow.enabled,
        reduce_motion: resolved.reduce_motion,
    })
}

/// Pure-Rust SHA-256 (FIPS 180-4), avoiding any C build dependency so the
/// crate builds in the default Nix `mkShellNoCC` dev shell.
pub fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(bytes.len() + 72);
    padded.extend_from_slice(bytes);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

/// Write `bytes` to `dir/file_name` only when the destination differs.
/// Atomic: temp file in the same directory, write_all, fsync, rename, dir
/// fsync; failures remove the temp file and keep the previous destination.
fn write_if_changed(dir: &Path, file_name: &str, bytes: &[u8]) -> Result<(), ThemeError> {
    let dest = dir.join(file_name);
    let unchanged = match fs::symlink_metadata(&dest) {
        Ok(meta) if meta.file_type().is_file() => fs::read(&dest)
            .map(|existing| existing == bytes)
            .unwrap_or(false),
        _ => false,
    };
    if unchanged {
        return Ok(());
    }

    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        counter
    ));
    let result: std::io::Result<()> = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o644);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &dest)?;
        let dir_file = File::open(dir)?;
        dir_file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_file(&tmp_path);
        return Err(ThemeError::Io {
            path: Some(dest.display().to_string()),
            message: err.to_string(),
        });
    }
    Ok(())
}

fn sanitize_ini_value(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Deterministic Fcitx5 classicui `theme.conf` for a resolved theme.
pub fn render_theme_conf(resolved: &ResolvedTheme) -> String {
    let p = &resolved.palette;
    let background = p.background.to_rgb_hex();
    let foreground = p.foreground.to_rgb_hex();
    let border = p.border.to_rgb_hex();
    let highlight = p.highlight.to_rgb_hex();
    let selection_background = p.selection_background.to_rgb_hex();
    let selection_foreground = p.selection_foreground.to_rgb_hex();
    let name = sanitize_ini_value(&resolved.spec.name);
    let description = sanitize_ini_value(&format!(
        "Glint theme {} (base {})",
        resolved.id(),
        resolved.spec.base
    ));

    let mut out = String::new();
    let mut push = |line: &str| {
        out.push_str(line);
        out.push('\n');
    };

    push("[Metadata]");
    push(&format!("Name={name}"));
    push("Version=1");
    push("Author=Glint");
    push(&format!("Description={description}"));
    push("ScaleWithDPI=True");
    push("");

    push("[InputPanel]");
    push(&format!("NormalColor={foreground}"));
    push(&format!("HighlightCandidateColor={selection_foreground}"));
    push(&format!("HighlightColor={foreground}"));
    push(&format!("HighlightBackgroundColor={selection_background}"));
    push("PageButtonAlignment=Last Candidate");
    push("");

    push("[InputPanel/TextMargin]");
    push("Left=5");
    push("Right=5");
    push("Top=5");
    push("Bottom=5");
    push("");

    push("[InputPanel/ContentMargin]");
    push("Left=2");
    push("Right=2");
    push("Top=2");
    push("Bottom=2");
    push("");

    push("[InputPanel/Background]");
    push(&format!("Color={background}"));
    push(&format!("BorderColor={border}"));
    push("BorderWidth=1");
    push("");

    push("[InputPanel/Background/Margin]");
    push("Left=2");
    push("Right=2");
    push("Top=2");
    push("Bottom=2");
    push("");

    push("[InputPanel/Highlight]");
    push(&format!("Color={highlight}"));
    push("");

    push("[InputPanel/Highlight/Margin]");
    push("Left=5");
    push("Right=5");
    push("Top=5");
    push("Bottom=5");
    push("");

    push("[Menu]");
    push(&format!("NormalColor={foreground}"));
    push(&format!("HighlightCandidateColor={selection_foreground}"));
    push("");

    push("[Menu/Background]");
    push(&format!("Color={background}"));
    push(&format!("BorderColor={border}"));
    push("BorderWidth=1");
    push("");

    push("[Menu/Background/Margin]");
    push("Left=2");
    push("Right=2");
    push("Top=2");
    push("Bottom=2");
    push("");

    push("[Menu/ContentMargin]");
    push("Left=2");
    push("Right=2");
    push("Top=2");
    push("Bottom=2");
    push("");

    push("[Menu/Highlight]");
    push(&format!("Color={highlight}"));
    push("");

    push("[Menu/Highlight/Margin]");
    push("Left=5");
    push("Right=5");
    push("Top=5");
    push("Bottom=5");
    push("");

    push("[Menu/Separator]");
    push(&format!("Color={border}"));
    push("");

    push("[Menu/TextMargin]");
    push("Left=5");
    push("Right=5");
    push("Top=5");
    push("Bottom=5");
    push("");

    push("[AccentColorField]");
    push("0=Input Panel Border");
    push("1=Input Panel Highlight Candidate Background");
    push("2=Input Panel Highlight");
    push("3=Menu Border");
    out
}

/// Deterministic, re-parseable `glint-theme.toml` describing the resolved
/// theme (resolved palette including system accent, glow params, font).
pub fn render_glint_theme_toml(resolved: &ResolvedTheme) -> String {
    let spec = &resolved.spec;
    let p = &resolved.palette;
    let mut out = String::new();
    let mut push = |line: &str| {
        out.push_str(line);
        out.push('\n');
    };

    push("schema_version = 1");
    push(&format!("id = {}", quote_toml(spec.id.as_str())));
    push(&format!("name = {}", quote_toml(spec.name.as_str())));
    push(&format!("base = {}", quote_toml(spec.base.as_str())));
    push(&format!("reduce_motion = {}", resolved.reduce_motion));
    push("");
    push("[colors]");
    // Fixed key order for deterministic output.
    push(&format!("accent = {}", quote_toml(&p.accent.to_hex())));
    push(&format!("background = {}", quote_toml(&p.background.to_hex())));
    push(&format!("border = {}", quote_toml(&p.border.to_hex())));
    push(&format!("foreground = {}", quote_toml(&p.foreground.to_hex())));
    push(&format!("highlight = {}", quote_toml(&p.highlight.to_hex())));
    push(&format!("muted = {}", quote_toml(&p.muted.to_hex())));
    push(&format!(
        "selection_background = {}",
        quote_toml(&p.selection_background.to_hex())
    ));
    push(&format!(
        "selection_foreground = {}",
        quote_toml(&p.selection_foreground.to_hex())
    ));
    push("");
    push("[glow]");
    push(&format!("duration_ms = {}", resolved.glow.duration_ms));
    push(&format!(
        "intensity = {}",
        format_float(resolved.glow.intensity as f64)
    ));
    push(&format!("enabled = {}", resolved.glow.enabled));
    if let Some(font) = &spec.font {
        push("");
        push("[font]");
        push(&format!("family = {}", quote_toml(font.family.as_str())));
        if let Some(size) = font.size {
            push(&format!("size = {}", format_float(size as f64)));
        }
    }
    out
}

fn format_float(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

fn quote_toml(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

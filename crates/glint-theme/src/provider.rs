//! Built-in Breeze themes and discovery of user theme packs under
//! `$XDG_DATA_HOME/glint-ime/themes/*.toml` (no rebuild required).

use crate::spec::{load_theme_file, validate_theme, ThemeError, ThemeSpec, MAX_THEME_FILE_BYTES, MAX_THEME_PACKS};
use std::fs;
use std::path::{Path, PathBuf};

pub const BREEZE_LIGHT_ID: &str = "glint-breeze-light";
pub const BREEZE_DARK_ID: &str = "glint-breeze-dark";
pub const BREEZE_LIGHT_BASE: &str = "breeze-light";
pub const BREEZE_DARK_BASE: &str = "breeze-dark";

/// The two built-in Breeze themes are compiled from the same declarative TOML
/// files shipped under `themes/`. Additional packs are loaded at runtime.
pub const BREEZE_LIGHT_TOML: &str = include_str!("../../../themes/glint-breeze-light.toml");
pub const BREEZE_DARK_TOML: &str = include_str!("../../../themes/glint-breeze-dark.toml");

/// Where a theme came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeSource {
    Builtin,
    UserFile(PathBuf),
}

impl ThemeSource {
    pub fn label(&self) -> String {
        match self {
            ThemeSource::Builtin => "builtin".to_string(),
            ThemeSource::UserFile(path) => format!("user:{}", path.display()),
        }
    }
}

/// Catalog entry with provenance.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeCatalogEntry {
    pub spec: ThemeSpec,
    pub source: ThemeSource,
}

/// Non-fatal warning produced while scanning theme packs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeWarning {
    pub path: Option<PathBuf>,
    pub message: String,
}

impl ThemeWarning {
    pub fn message(&self) -> String {
        match &self.path {
            Some(p) => format!("{}: {}", p.display(), self.message),
            None => self.message.clone(),
        }
    }
}

/// Result of scanning built-ins plus the user theme directory.
#[derive(Debug, Clone, Default)]
pub struct ThemeCatalog {
    pub entries: Vec<ThemeCatalogEntry>,
    pub warnings: Vec<ThemeWarning>,
}

impl ThemeCatalog {
    pub fn ids(&self) -> Vec<String> {
        self.entries.iter().map(|e| e.spec.id.clone()).collect()
    }

    pub fn find(&self, id: &str) -> Option<&ThemeCatalogEntry> {
        self.entries.iter().find(|e| e.spec.id == id)
    }
}

/// Provides built-in Breeze presets and runtime-loaded theme packs.
#[derive(Debug, Clone)]
pub struct ThemeProvider {
    user_theme_dir: PathBuf,
}

impl ThemeProvider {
    /// Provider rooted at an explicit `$XDG_DATA_HOME`-like directory.
    pub fn from_data_home(data_home: &Path) -> Self {
        Self {
            user_theme_dir: data_home.join("glint-ime").join("themes"),
        }
    }

    /// Provider with an explicit user theme directory.
    pub fn with_user_dir(user_theme_dir: impl Into<PathBuf>) -> Self {
        Self {
            user_theme_dir: user_theme_dir.into(),
        }
    }

    /// Resolve `$XDG_DATA_HOME` (or `$HOME/.local/share`) and use
    /// `glint-ime/themes` beneath it.
    pub fn from_env() -> Result<Self, ThemeError> {
        let data_home = if let Some(v) = std::env::var_os("XDG_DATA_HOME") {
            let p = PathBuf::from(v);
            if !p.as_os_str().is_empty() {
                Some(p)
            } else {
                None
            }
        } else {
            None
        };
        let data_home = data_home.or_else(|| {
            std::env::var_os("HOME").and_then(|h| {
                let p = PathBuf::from(h);
                if p.as_os_str().is_empty() {
                    None
                } else {
                    Some(p.join(".local").join("share"))
                }
            })
        });
        match data_home {
            Some(home) => Ok(Self::from_data_home(&home)),
            None => Err(ThemeError::InvalidRequest(
                "cannot resolve XDG_DATA_HOME or HOME for theme packs".to_string(),
            )),
        }
    }

    pub fn user_theme_dir(&self) -> &Path {
        &self.user_theme_dir
    }

    /// Built-in Breeze Light/Dark themes parsed from the embedded TOML files.
    pub fn builtin_specs() -> Vec<ThemeSpec> {
        [
            (BREEZE_LIGHT_ID, BREEZE_LIGHT_TOML),
            (BREEZE_DARK_ID, BREEZE_DARK_TOML),
        ]
        .into_iter()
        .filter_map(|(id, toml)| match ThemeSpec::from_toml_str(toml) {
            Ok(spec) => {
                debug_assert_eq!(spec.id, id);
                Some(spec)
            }
            Err(_) => None,
        })
        .collect()
    }

    /// Get a built-in spec by id or base alias.
    pub fn builtin(id_or_base: &str) -> Option<ThemeSpec> {
        Self::builtin_specs()
            .into_iter()
            .find(|s| s.id == id_or_base || s.base == id_or_base)
    }

    /// Scan built-ins then user packs every call (new packs require no
    /// rebuild or restart). Invalid/oversized/duplicate packs are skipped
    /// with warnings.
    pub fn discover(&self) -> ThemeCatalog {
        let mut catalog = ThemeCatalog::default();
        let mut seen_ids: Vec<String> = Vec::new();

        for spec in Self::builtin_specs() {
            match validate_theme(&spec) {
                Ok(()) => {
                    seen_ids.push(spec.id.clone());
                    catalog.entries.push(ThemeCatalogEntry {
                        spec,
                        source: ThemeSource::Builtin,
                    });
                }
                Err(err) => catalog.warnings.push(ThemeWarning {
                    path: None,
                    message: format!("built-in theme '{}' invalid: {err}", spec.id),
                }),
            }
        }
        if catalog.entries.is_empty() {
            // Should never happen with shipped files; still warn loudly.
            catalog.warnings.push(ThemeWarning {
                path: None,
                message: "no built-in themes available".to_string(),
            });
        }

        let dir = &self.user_theme_dir;
        let metadata = match fs::metadata(dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return catalog,
            Err(e) => {
                catalog.warnings.push(ThemeWarning {
                    path: Some(dir.clone()),
                    message: format!("cannot inspect theme directory: {e}"),
                });
                return catalog;
            }
        };
        if !metadata.is_dir() {
            catalog.warnings.push(ThemeWarning {
                path: Some(dir.clone()),
                message: "theme pack path is not a directory".to_string(),
            });
            return catalog;
        }

        let mut paths: Vec<PathBuf> = Vec::new();
        match fs::read_dir(dir) {
            Ok(iter) => {
                for entry in iter {
                    match entry {
                        Ok(ent) => {
                            let path = ent.path();
                            let is_toml = path
                                .extension()
                                .and_then(|s| s.to_str())
                                .map(|s| s.eq_ignore_ascii_case("toml"))
                                .unwrap_or(false);
                            if is_toml {
                                paths.push(path);
                            }
                        }
                        Err(e) => catalog.warnings.push(ThemeWarning {
                            path: Some(dir.clone()),
                            message: format!("failed to read directory entry: {e}"),
                        }),
                    }
                }
            }
            Err(e) => {
                catalog.warnings.push(ThemeWarning {
                    path: Some(dir.clone()),
                    message: format!("cannot read theme directory: {e}"),
                });
                return catalog;
            }
        }
        paths.sort();

        if paths.len() > MAX_THEME_PACKS {
            catalog.warnings.push(ThemeWarning {
                path: Some(dir.clone()),
                message: format!(
                    "theme pack count {} exceeds limit {}; extra files ignored",
                    paths.len(),
                    MAX_THEME_PACKS
                ),
            });
            paths.truncate(MAX_THEME_PACKS);
        }

        for path in paths {
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    catalog.warnings.push(ThemeWarning {
                        path: Some(path.clone()),
                        message: format!("cannot stat theme pack: {e}"),
                    });
                    continue;
                }
            };
            if !meta.file_type().is_file() && !meta.file_type().is_symlink() {
                catalog.warnings.push(ThemeWarning {
                    path: Some(path.clone()),
                    message: "theme pack is not a regular file".to_string(),
                });
                continue;
            }
            if meta.len() > MAX_THEME_FILE_BYTES as u64 {
                catalog.warnings.push(ThemeWarning {
                    path: Some(path.clone()),
                    message: format!(
                        "theme pack size {} exceeds limit {} bytes; skipped",
                        meta.len(),
                        MAX_THEME_FILE_BYTES
                    ),
                });
                continue;
            }
            match load_theme_file(&path) {
                Ok(spec) => {
                    if seen_ids.contains(&spec.id) {
                        catalog.warnings.push(ThemeWarning {
                            path: Some(path.clone()),
                            message: format!(
                                "duplicate theme id '{}' ignored (built-in or earlier pack kept)",
                                spec.id
                            ),
                        });
                        continue;
                    }
                    seen_ids.push(spec.id.clone());
                    catalog.entries.push(ThemeCatalogEntry {
                        spec,
                        source: ThemeSource::UserFile(path),
                    });
                }
                Err(err) => catalog.warnings.push(ThemeWarning {
                    path: Some(path.clone()),
                    message: format!("invalid theme pack skipped: {err}"),
                }),
            }
        }
        catalog
    }

    /// Find one valid theme by exact id (re-scans user packs).
    pub fn get(&self, id: &str) -> Option<ThemeSpec> {
        self.discover().find(id).map(|e| e.spec.clone())
    }
}

//! Mozc OSS dictionary TSV importer.
//!
//! Mozc source files (`dictionaryNN.txt`) are TSV rows:
//! `reading <TAB> left_id <TAB> right_id <TAB> cost <TAB> surface [extra...]`.
//! This converter maps them to the common entry schema:
//! `pos = "mozc:<left_id>:<right_id>"`, `freq = None`, and prefix metadata
//! (source/license/pack id/version) supplied by the caller.
//!
//! Real Mozc data is NOT shipped with this repository. The checked-in fixture is
//! synthetic and its provenance/license/SHA-256 is recorded in
//! `tests/fixtures/dict/README.md`. Real conversions go to `artifacts/` (ignored).

use std::path::{Path, PathBuf};

use crate::entry::{deduplicate, Limits};
use crate::error::{DictError, Result};
use crate::store::ImportOptions;
use crate::validate::{validate_metadata, validate_pack_id, validate_version};

pub const DEFAULT_MOZC_GENERATOR: &str = concat!("glint-dict mozc-importer ", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone)]
pub struct MozcImportOptions {
    pub pack_id: String,
    pub version: String,
    pub license: String,
    pub source: String,
    pub generator: String,
    pub depends: Vec<String>,
    pub created_at: Option<String>,
    pub limits: Limits,
}

impl MozcImportOptions {
    pub fn new(
        pack_id: impl Into<String>,
        version: impl Into<String>,
        license: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            pack_id: pack_id.into(),
            version: version.into(),
            license: license.into(),
            source: source.into(),
            generator: DEFAULT_MOZC_GENERATOR.to_string(),
            depends: Vec::new(),
            created_at: None,
            limits: Limits::default(),
        }
    }

    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_generator(mut self, generator: impl Into<String>) -> Self {
        self.generator = generator.into();
        self
    }

    pub fn with_created_at(mut self, created_at: impl Into<String>) -> Self {
        self.created_at = Some(created_at.into());
        self
    }

    pub fn with_depends(mut self, depends: Vec<String>) -> Self {
        self.depends = depends;
        self
    }

    pub fn validate(&self) -> Result<()> {
        validate_pack_id(&self.pack_id)?;
        validate_version(&self.version)?;
        validate_metadata("license", &self.license)?;
        validate_metadata("source", &self.source)?;
        validate_metadata("generator", &self.generator)?;
        for dep in &self.depends {
            validate_metadata("depends entry", dep)?;
        }
        if let Some(created_at) = &self.created_at {
            validate_metadata("created_at", created_at)?;
        }
        Ok(())
    }

    /// Convert to the generic pack import options (same metadata and limits).
    pub fn to_import_options(&self) -> ImportOptions {
        ImportOptions {
            pack_id: self.pack_id.clone(),
            version: self.version.clone(),
            depends: self.depends.clone(),
            license: self.license.clone(),
            source: self.source.clone(),
            generator: self.generator.clone(),
            created_at: self.created_at.clone(),
            limits: self.limits,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MozcConversion {
    pub entries: Vec<crate::entry::Entry>,
    pub raw_rows: usize,
    pub duplicates: usize,
}

/// Parse one Mozc OSS dictionary TSV byte buffer.
pub fn convert_mozc_tsv_bytes(bytes: &[u8], options: &MozcImportOptions) -> Result<MozcConversion> {
    options.validate()?;
    let mut raw_rows = 0usize;
    let entries = parse_mozc_rows(bytes, options, &mut raw_rows, None)?;
    let (entries, duplicates) = deduplicate(entries);
    Ok(MozcConversion {
        entries,
        raw_rows,
        duplicates,
    })
}

/// Parse one or more Mozc OSS dictionary TSV files as a single logical pack.
/// Trailing metadata columns after `surface` are ignored, matching Mozc source.
pub fn convert_mozc_files(paths: &[PathBuf], options: &MozcImportOptions) -> Result<MozcConversion> {
    options.validate()?;
    if paths.is_empty() {
        return Err(DictError::Invalid("no Mozc input files provided".into()));
    }
    let mut all = Vec::new();
    let mut raw_rows = 0usize;
    for path in paths {
        let bytes = read_input(path, options)?;
        let mut rows = parse_mozc_rows(&bytes, options, &mut raw_rows, Some(options.limits.max_entries))?;
        all.append(&mut rows);
        if raw_rows > options.limits.max_entries {
            return Err(DictError::Limit(format!(
                "total Mozc rows {raw_rows} exceeds max_entries {}",
                options.limits.max_entries
            )));
        }
    }
    if raw_rows == 0 {
        return Err(DictError::Schema("Mozc input contains no rows".into()));
    }
    let (entries, duplicates) = deduplicate(all);
    Ok(MozcConversion {
        entries,
        raw_rows,
        duplicates,
    })
}

fn read_input(path: &Path, options: &MozcImportOptions) -> Result<Vec<u8>> {
    let meta = std::fs::metadata(path).map_err(DictError::io)?;
    if meta.len() > options.limits.max_file_bytes {
        return Err(DictError::Limit(format!(
            "Mozc input {} is {} bytes, limit is {}",
            path.display(),
            meta.len(),
            options.limits.max_file_bytes
        )));
    }
    std::fs::read(path).map_err(DictError::io)
}

fn parse_mozc_rows(
    bytes: &[u8],
    options: &MozcImportOptions,
    raw_rows: &mut usize,
    global_max: Option<usize>,
) -> Result<Vec<crate::entry::Entry>> {
    if bytes.len() as u64 > options.limits.max_file_bytes {
        return Err(DictError::Limit(format!(
            "Mozc input is {} bytes, limit is {}",
            bytes.len(),
            options.limits.max_file_bytes
        )));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|e| DictError::Utf8(format!("Mozc input is not valid UTF-8: {e}")))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut entries = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.len() > options.limits.max_line_bytes {
            return Err(DictError::Limit(format!(
                "Mozc line {line_no} is {} bytes, limit is {}",
                line.len(),
                options.limits.max_line_bytes
            )));
        }
        if line.is_empty() {
            return Err(DictError::Schema(format!(
                "Mozc line {line_no}: blank line"
            )));
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            return Err(DictError::Schema(format!(
                "Mozc line {line_no}: expected at least 5 columns (reading, left_id, right_id, cost, surface), got {}",
                cols.len()
            )));
        }
        let reading = cols[0];
        let left_id: u16 = cols[1].parse().map_err(|_| {
            DictError::Schema(format!(
                "Mozc line {line_no}: invalid left_id {:?}",
                cols[1]
            ))
        })?;
        let right_id: u16 = cols[2].parse().map_err(|_| {
            DictError::Schema(format!(
                "Mozc line {line_no}: invalid right_id {:?}",
                cols[2]
            ))
        })?;
        let cost: i32 = cols[3].parse().map_err(|_| {
            DictError::Schema(format!(
                "Mozc line {line_no}: invalid cost {:?}",
                cols[3]
            ))
        })?;
        let surface = cols[4];
        *raw_rows += 1;
        let limit = global_max.unwrap_or(options.limits.max_entries);
        if *raw_rows > limit {
            return Err(DictError::Limit(format!(
                "Mozc row count {} exceeds max_entries {}",
                *raw_rows, limit
            )));
        }
        let mut entry = crate::entry::Entry {
            reading: reading.to_string(),
            surface: surface.to_string(),
            pos: format!("mozc:{left_id}:{right_id}"),
            cost,
            freq: None,
            source: options.source.clone(),
            license: options.license.clone(),
            pack_id: options.pack_id.clone(),
            pack_version: options.version.clone(),
        };
        entry
            .normalize()
            .map_err(|e| DictError::Schema(format!("Mozc line {line_no}: {e}")))?;
        entries.push(entry);
    }
    if entries.is_empty() {
        return Err(DictError::Schema("Mozc input contains no rows".into()));
    }
    Ok(entries)
}

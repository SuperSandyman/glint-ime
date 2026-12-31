//! Pack manifest schema and validation.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DictError, Result};
use crate::validate::{
    validate_file_name, validate_metadata, validate_pack_id, validate_version,
    MANIFEST_SCHEMA_VERSION,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub pack_id: String,
    pub version: String,
    pub entries: usize,
    pub files: Vec<ManifestFile>,
    #[serde(default)]
    pub depends: Vec<String>,
    pub license: String,
    pub source: String,
    pub created_at: String,
    pub generator: String,
}

impl Manifest {
    pub fn new(
        pack_id: impl Into<String>,
        version: impl Into<String>,
        entries: usize,
        files: Vec<ManifestFile>,
        depends: Vec<String>,
        license: impl Into<String>,
        source: impl Into<String>,
        created_at: impl Into<String>,
        generator: impl Into<String>,
    ) -> Self {
        Self {
            schema_version: MANIFEST_SCHEMA_VERSION,
            pack_id: pack_id.into(),
            version: version.into(),
            entries,
            files,
            depends,
            license: license.into(),
            source: source.into(),
            created_at: created_at.into(),
            generator: generator.into(),
        }
    }

    /// Optional `freq`? Not part of the manifest contract. Byte-size and hash
    /// are per file in `files`.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(DictError::manifest(format!(
                "unsupported schema_version {} (supported: {})",
                self.schema_version, MANIFEST_SCHEMA_VERSION
            )));
        }
        validate_pack_id(&self.pack_id)
            .map_err(|e| DictError::manifest(format!("invalid pack_id: {e}")))?;
        validate_version(&self.version)
            .map_err(|e| DictError::manifest(format!("invalid version: {e}")))?;
        if self.entries == 0 {
            return Err(DictError::manifest("manifest entries must be > 0"));
        }
        if self.files.is_empty() {
            return Err(DictError::manifest("manifest files must not be empty"));
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut has_entries_tsv = false;
        for file in &self.files {
            validate_file_name(&file.name)
                .map_err(|e| DictError::manifest(format!("invalid file name: {e}")))?;
            if !seen.insert(file.name.as_str()) {
                return Err(DictError::manifest(format!(
                    "duplicate manifest file: {}",
                    file.name
                )));
            }
            if file.sha256.len() != 64
                || !file
                    .sha256
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                return Err(DictError::manifest(format!(
                    "invalid sha256 for {}: expected 64 lowercase hex chars",
                    file.name
                )));
            }
            if file.name == "entries.tsv" {
                has_entries_tsv = true;
            }
        }
        if !has_entries_tsv {
            return Err(DictError::manifest(
                "manifest must list entries.tsv in files",
            ));
        }
        for dep in &self.depends {
            validate_metadata("depends entry", dep)?;
        }
        validate_metadata("license", &self.license)?;
        validate_metadata("source", &self.source)?;
        validate_metadata("created_at", &self.created_at)?;
        validate_metadata("generator", &self.generator)?;
        Ok(())
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Format the current UTC time as RFC3339 to seconds, without external crates.
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

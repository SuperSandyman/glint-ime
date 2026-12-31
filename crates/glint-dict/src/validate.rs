//! Validation helpers for path segments and metadata strings.

use crate::error::{DictError, Result};

/// Reserved pack namespace for the user dictionary. Pack imports cannot use it.
pub const USER_PACK_ID: &str = "user";
pub const STATE_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

fn is_safe_ascii_segment_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// Validate a pack id or version used as a directory component.
pub fn validate_segment(label: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(DictError::invalid(format!("{label} must not be empty")));
    }
    if value.len() > 128 {
        return Err(DictError::invalid(format!("{label} is too long")));
    }
    if value == "." || value == ".." {
        return Err(DictError::invalid(format!("{label} must not be '.' or '..'")));
    }
    if !value.chars().all(is_safe_ascii_segment_char) {
        return Err(DictError::invalid(format!(
            "{label} contains characters outside [A-Za-z0-9._-]: {value:?}"
        )));
    }
    Ok(())
}

pub fn validate_pack_id(pack_id: &str) -> Result<()> {
    validate_segment("pack_id", pack_id)?;
    if pack_id == USER_PACK_ID {
        return Err(DictError::invalid(
            "pack_id 'user' is reserved for the user dictionary namespace",
        ));
    }
    Ok(())
}

pub fn validate_version(version: &str) -> Result<()> {
    validate_segment("version", version)
}

/// Manifest file names must be single path components inside the pack directory.
pub fn validate_file_name(name: &str) -> Result<()> {
    validate_segment("file name", name)
}

/// Validate free-form metadata (source/license/pos/generator) that must be non-empty
/// and free of control characters.
pub fn validate_metadata(label: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(DictError::invalid(format!("{label} must not be empty")));
    }
    if value.chars().any(|c| c.is_control()) {
        return Err(DictError::invalid(format!(
            "{label} contains a control character"
        )));
    }
    if value.len() > 4096 {
        return Err(DictError::invalid(format!("{label} is too long")));
    }
    Ok(())
}

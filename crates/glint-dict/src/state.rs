//! Enabled-pack state and previous-state snapshot for rollback.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{DictError, Result};
use crate::validate::{validate_pack_id, validate_segment, validate_version, STATE_SCHEMA_VERSION};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct State {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub enabled: BTreeMap<String, String>,
}

impl State {
    pub fn empty() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            enabled: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != STATE_SCHEMA_VERSION {
            return Err(DictError::state(format!(
                "unsupported state schema_version {} (supported: {})",
                self.schema_version, STATE_SCHEMA_VERSION
            )));
        }
        for (pack_id, version) in &self.enabled {
            validate_pack_id(pack_id)
                .map_err(|e| DictError::state(format!("invalid enabled pack_id: {e}")))?;
            validate_segment("enabled version", version)
                .map_err(|e| DictError::state(format!("invalid enabled version: {e}")))?;
            let _ = validate_version(version);
        }
        Ok(())
    }

    /// Deterministic JSON bytes with trailing newline.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| DictError::state(format!("failed to serialize state: {e}")))?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Parse strict JSON (unknown fields rejected, schema validated).
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self> {
        let state: State = serde_json::from_slice(bytes)
            .map_err(|e| DictError::state(format!("corrupt state JSON: {e}")))?;
        state.validate()?;
        Ok(state)
    }
}

//! Dictionary normalization, import and storage for Glint IME.

pub mod axes;
pub mod entry;
pub mod error;
pub mod manifest;
pub mod mozc;
pub mod normalize;
pub mod state;
pub mod store;
pub mod validate;

pub use axes::{CandidateAxes, DictionaryCost, ModelScore};
pub use entry::{parse_common_tsv, write_common_tsv, Entry, Limits};
pub use error::{DictError, Result};
pub use manifest::{Manifest, ManifestFile};
pub use mozc::{convert_mozc_files, convert_mozc_tsv_bytes, MozcConversion, MozcImportOptions};
pub use normalize::{fold_katakana_to_hiragana, normalize_reading, normalize_surface};
pub use state::State;
pub use store::{
    atomic_write, default_dict_root, verify_pack_dir, DictManager, Dictionary, ImportOptions,
    InstalledPack, VerifiedPack, DEFAULT_GENERATOR,
};
pub use validate::{MANIFEST_SCHEMA_VERSION, STATE_SCHEMA_VERSION, USER_PACK_ID};

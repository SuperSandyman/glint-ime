//! Dictionary storage: packs, atomic import, state enable/disable/rollback,
//! user dictionary separation and lookup.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::entry::{
    deduplicate, parse_common_tsv, sort_entries, write_common_tsv, Entry, Limits,
};
use crate::error::{DictError, Result};
use crate::manifest::{now_rfc3339, sha256_hex, Manifest, ManifestFile};
use crate::normalize::normalize_reading;
use crate::state::State;
use crate::validate::{
    validate_file_name, validate_metadata, validate_pack_id, validate_version, USER_PACK_ID,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub const DEFAULT_GENERATOR: &str = concat!("glint-dict ", env!("CARGO_PKG_VERSION"));

/// Options describing a pack to build/install.
#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub pack_id: String,
    pub version: String,
    pub depends: Vec<String>,
    pub license: String,
    pub source: String,
    pub generator: String,
    pub created_at: Option<String>,
    pub limits: Limits,
}

impl ImportOptions {
    pub fn new(
        pack_id: impl Into<String>,
        version: impl Into<String>,
        license: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            pack_id: pack_id.into(),
            version: version.into(),
            depends: Vec::new(),
            license: license.into(),
            source: source.into(),
            generator: DEFAULT_GENERATOR.to_string(),
            created_at: None,
            limits: Limits::default(),
        }
    }

    pub fn with_depends(mut self, depends: Vec<String>) -> Self {
        self.depends = depends;
        self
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

    pub fn validate(&self) -> Result<()> {
        validate_pack_id(&self.pack_id)?;
        validate_version(&self.version)?;
        for dep in &self.depends {
            validate_metadata("depends entry", dep)?;
        }
        validate_metadata("license", &self.license)?;
        validate_metadata("source", &self.source)?;
        validate_metadata("generator", &self.generator)?;
        if let Some(created_at) = &self.created_at {
            validate_metadata("created_at", created_at)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct InstalledPack {
    pub pack_id: String,
    pub version: String,
    pub path: PathBuf,
    pub manifest: Manifest,
    pub raw_rows: usize,
    pub duplicates: usize,
}

#[derive(Debug, Clone)]
pub struct VerifiedPack {
    pub path: PathBuf,
    pub manifest: Manifest,
    pub entries: Vec<Entry>,
}

/// Resolve `$XDG_DATA_HOME/glint-ime/dict` (or `$HOME/.local/share/glint-ime/dict`).
/// Only called explicitly by the binary; tests always pass an isolated root.
pub fn default_dict_root() -> Result<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return Ok(PathBuf::from(xdg).join("glint-ime").join("dict"));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("glint-ime")
                .join("dict"));
        }
    }
    Err(DictError::State(
        "cannot resolve dictionary root: neither XDG_DATA_HOME nor HOME is set".into(),
    ))
}

fn state_path(root: &Path) -> PathBuf {
    root.join("state.json")
}
fn previous_state_path(root: &Path) -> PathBuf {
    root.join("state.previous.json")
}
fn user_path(root: &Path) -> PathBuf {
    root.join("user.tsv")
}
fn pack_path(root: &Path, pack_id: &str, version: &str) -> PathBuf {
    root.join("packs").join(pack_id).join(version)
}

fn unique_temp_path(parent: &Path, label: &str) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{label}.tmp-{}-{n}", std::process::id()))
}

fn sync_dir_best_effort(dir: &Path) {
    let _ = File::open(dir).and_then(|f| f.sync_all());
}

/// Atomically write `bytes` to `path` using a same-directory temp file + rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(DictError::io)?;
        let temp = unique_temp_path(parent, "write");
        let write_result = (|| -> Result<()> {
            let mut file = File::create(&temp).map_err(DictError::io)?;
            file.write_all(bytes).map_err(DictError::io)?;
            file.sync_all().map_err(DictError::io)?;
            drop(file);
            fs::rename(&temp, path).map_err(DictError::io)?;
            sync_dir_best_effort(parent);
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        write_result
    } else {
        Err(DictError::Invalid("target path has no parent directory".into()))
    }
}

fn read_limited(path: &Path, max_bytes: u64, label: &str) -> Result<Vec<u8>> {
    let meta = fs::metadata(path)
        .map_err(|e| DictError::Manifest(format!("missing {label} {}: {e}", path.display())))?;
    if meta.len() > max_bytes {
        return Err(DictError::Limit(format!(
            "{label} {} is {} bytes, limit is {}",
            path.display(),
            meta.len(),
            max_bytes
        )));
    }
    fs::read(path).map_err(DictError::io)
}

/// Verify a pack directory strictly: manifest JSON, schema version, safe names,
/// each listed file's byte length and SHA-256, `entries.tsv` UTF-8/schema/limits,
/// duplicate-free canonical keys, entry count and pack namespace identity.
pub fn verify_pack_dir(dir: &Path, limits: Limits) -> Result<VerifiedPack> {
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(DictError::Manifest(format!(
            "missing manifest.json in {}",
            dir.display()
        )));
    }
    let manifest_bytes = read_limited(&manifest_path, limits.max_file_bytes, "manifest.json")?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| DictError::Manifest(format!("corrupt manifest JSON: {e}")))?;
    manifest.validate()?;

    let mut entries_bytes: Option<Vec<u8>> = None;
    for file in &manifest.files {
        validate_file_name(&file.name)?;
        let path = dir.join(&file.name);
        if !path.is_file() {
            return Err(DictError::Manifest(format!(
                "manifest lists missing file {}",
                file.name
            )));
        }
        let bytes = read_limited(&path, limits.max_file_bytes, &file.name)?;
        if bytes.len() as u64 != file.bytes {
            return Err(DictError::Manifest(format!(
                "file {} byte size mismatch: manifest {}, actual {}",
                file.name,
                file.bytes,
                bytes.len()
            )));
        }
        let actual_hash = sha256_hex(&bytes);
        if actual_hash != file.sha256 {
            return Err(DictError::Manifest(format!(
                "file {} sha256 mismatch: manifest {}, actual {}",
                file.name, file.sha256, actual_hash
            )));
        }
        if file.name == "entries.tsv" {
            entries_bytes = Some(bytes);
        }
    }
    let entries_bytes = entries_bytes
        .ok_or_else(|| DictError::Manifest("entries.tsv was not loaded".into()))?;
    let parsed = parse_common_tsv(&entries_bytes, limits)
        .map_err(|e| DictError::Manifest(format!("invalid entries.tsv: {e}")))?;
    if parsed.duplicates > 0 {
        return Err(DictError::Manifest(format!(
            "entries.tsv contains {} duplicate key(s); importer must deduplicate",
            parsed.duplicates
        )));
    }
    if manifest.entries != parsed.raw_count || manifest.entries != parsed.entries.len() {
        return Err(DictError::Manifest(format!(
            "manifest entries {} does not match entries.tsv rows {}",
            manifest.entries, parsed.raw_count
        )));
    }
    for entry in &parsed.entries {
        if entry.pack_id != manifest.pack_id || entry.pack_version != manifest.version {
            return Err(DictError::Manifest(format!(
                "entry {} / {} is outside manifest namespace {} / {}",
                entry.pack_id, entry.pack_version, manifest.pack_id, manifest.version
            )));
        }
    }
    Ok(VerifiedPack {
        path: dir.to_path_buf(),
        manifest,
        entries: parsed.entries,
    })
}

pub fn load_state(root: &Path) -> Result<State> {
    let path = state_path(root);
    if !path.exists() {
        return Ok(State::empty());
    }
    let bytes = fs::read(&path)
        .map_err(|e| DictError::state(format!("cannot read {}: {e}", path.display())))?;
    State::from_json_bytes(&bytes)
}

fn save_state_with_previous(root: &Path, old: &State, new: &State) -> Result<()> {
    old.validate()?;
    new.validate()?;
    let old_bytes = old.to_json_bytes()?;
    let new_bytes = new.to_json_bytes()?;
    // Previous snapshot first: if writing state.json fails afterwards, state.json
    // still contains the old valid state (fail-closed, no partial write).
    atomic_write(&previous_state_path(root), &old_bytes)?;
    atomic_write(&state_path(root), &new_bytes)?;
    Ok(())
}

/// In-memory verified snapshot of enabled packs plus the separated user
/// dictionary. `lookup` returns a Vec<Entry> ordered by: user dictionary first
/// (cost ascending), then enabled packs across all packs (cost ascending).
#[derive(Debug, Clone)]
pub struct Dictionary {
    pub root: PathBuf,
    pub state: State,
    user: Vec<Entry>,
    packs: Vec<Entry>,
    user_error: Option<String>,
}

impl Dictionary {
    pub fn load(root: &Path, limits: Limits) -> Result<Self> {
        let state = load_state(root)?;
        let mut packs = Vec::new();
        for (pack_id, version) in &state.enabled {
            let dir = pack_path(root, pack_id, version);
            let verified = verify_pack_dir(&dir, limits).map_err(|e| {
                DictError::Manifest(format!(
                    "enabled pack {pack_id}/{version} failed verification: {e}"
                ))
            })?;
            packs.extend(verified.entries);
        }
        sort_packs(&mut packs);

        let (user, user_error) = load_user(root, limits);
        Ok(Self {
            root: root.to_path_buf(),
            state,
            user,
            packs,
            user_error,
        })
    }

    /// User dictionary errors never fail pack loading; the user tier is simply
    /// empty and the error is exposed here for diagnostics.
    pub fn user_error(&self) -> Option<&str> {
        self.user_error.as_deref()
    }

    pub fn lookup(&self, reading: &str) -> Vec<Entry> {
        let normalized = normalize_reading(reading);
        let mut out = self.user_matches(&normalized);
        out.extend(self.pack_matches(&normalized));
        out
    }

    pub fn lookup_user(&self, reading: &str) -> Vec<Entry> {
        self.user_matches(&normalize_reading(reading))
    }

    pub fn lookup_packs(&self, reading: &str) -> Vec<Entry> {
        self.pack_matches(&normalize_reading(reading))
    }

    fn user_matches(&self, reading: &str) -> Vec<Entry> {
        let start = self
            .user
            .partition_point(|e| e.reading.as_str() < reading);
        let end = self
            .user
            .partition_point(|e| e.reading.as_str() <= reading);
        self.user[start..end].to_vec()
    }

    fn pack_matches(&self, reading: &str) -> Vec<Entry> {
        let start = self
            .packs
            .partition_point(|e| e.reading.as_str() < reading);
        let end = self
            .packs
            .partition_point(|e| e.reading.as_str() <= reading);
        self.packs[start..end].to_vec()
    }
}

fn sort_user(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        (&a.reading, a.cost, &a.surface, &a.pos, &a.source).cmp(&(
            &b.reading,
            b.cost,
            &b.surface,
            &b.pos,
            &b.source,
        ))
    });
}

fn sort_packs(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        (
            &a.reading,
            a.cost,
            &a.pack_id,
            &a.pack_version,
            &a.source,
            &a.surface,
            &a.pos,
        )
            .cmp(&(
                &b.reading,
                b.cost,
                &b.pack_id,
                &b.pack_version,
                &b.source,
                &b.surface,
                &b.pos,
            ))
    });
}

pub fn load_user(root: &Path, limits: Limits) -> (Vec<Entry>, Option<String>) {
    let path = user_path(root);
    if !path.exists() {
        return (Vec::new(), None);
    }
    match load_user_inner(&path, limits) {
        Ok(entries) => (entries, None),
        Err(err) => (Vec::new(), Some(err.to_string())),
    }
}

fn load_user_inner(path: &Path, limits: Limits) -> Result<Vec<Entry>> {
    let bytes = fs::read(path).map_err(DictError::io)?;
    let parsed = parse_common_tsv(&bytes, limits)?;
    let mut entries = parsed.entries;
    for entry in &entries {
        if entry.pack_id != USER_PACK_ID || entry.pack_version != USER_PACK_ID {
            return Err(DictError::State(format!(
                "user.tsv entry is outside user namespace: {} / {}",
                entry.pack_id, entry.pack_version
            )));
        }
    }
    sort_user(&mut entries);
    Ok(entries)
}

/// Manager for one isolated dictionary root (`$XDG_DATA_HOME/glint-ime/dict`).
#[derive(Debug, Clone)]
pub struct DictManager {
    root: PathBuf,
    limits: Limits,
}

impl DictManager {
    pub fn open(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            limits: Limits::default(),
        }
    }

    pub fn with_limits(root: impl Into<PathBuf>, limits: Limits) -> Self {
        Self {
            root: root.into(),
            limits,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn state(&self) -> Result<State> {
        load_state(&self.root)
    }

    /// Load the verified snapshot (enabled packs + separated user dictionary).
    pub fn load(&self) -> Result<Dictionary> {
        Dictionary::load(&self.root, self.limits)
    }

    /// Convenience lookup; loads a verified snapshot and returns cost-ordered
    /// entries (user tier first, then enabled packs).
    pub fn lookup(&self, reading: &str) -> Result<Vec<Entry>> {
        Ok(self.load()?.lookup(reading))
    }

    /// Import a common TSV file as a new pack version. Existing target pack
    /// version is never overwritten. Writes staged temp directory then renames.
    pub fn import_tsv(&self, input: &Path, options: &ImportOptions) -> Result<InstalledPack> {
        let bytes = fs::read(input).map_err(DictError::io)?;
        self.import_tsv_bytes(&bytes, options)
    }

    pub fn import_tsv_bytes(
        &self,
        bytes: &[u8],
        options: &ImportOptions,
    ) -> Result<InstalledPack> {
        options.validate()?;
        let parsed = parse_common_tsv(bytes, options.limits)?;
        let mut entries = parsed.entries;
        for entry in &mut entries {
            entry.pack_id = options.pack_id.clone();
            entry.pack_version = options.version.clone();
            entry.validate()?;
        }
        let (entries, _) = deduplicate(entries);
        self.import_entries(entries, options, parsed.raw_count, parsed.duplicates)
    }

    /// Import already-converted entries (used by the Mozc importer). Entries are
    /// validated, forced into the options' pack namespace, sorted canonically,
    /// written to a staging directory, verified, then atomically renamed.
    pub fn import_entries(
        &self,
        entries: Vec<Entry>,
        options: &ImportOptions,
        raw_rows: usize,
        duplicates: usize,
    ) -> Result<InstalledPack> {
        options.validate()?;
        if entries.is_empty() {
            return Err(DictError::schema("cannot import a pack with zero entries"));
        }
        let mut entries = entries;
        for entry in &mut entries {
            entry.pack_id = options.pack_id.clone();
            entry.pack_version = options.version.clone();
            entry.normalize()?;
        }
        let (mut entries, extra_dups) = deduplicate(entries);
        if entries.is_empty() {
            return Err(DictError::schema("cannot import a pack with zero entries"));
        }
        if entries.len() > options.limits.max_entries {
            return Err(DictError::limit(format!(
                "entry count {} exceeds max_entries {}",
                entries.len(),
                options.limits.max_entries
            )));
        }
        sort_entries(&mut entries);
        let tsv = write_common_tsv(&entries)?;
        if tsv.len() as u64 > options.limits.max_file_bytes {
            return Err(DictError::limit(format!(
                "generated entries.tsv is {} bytes, limit is {}",
                tsv.len(),
                options.limits.max_file_bytes
            )));
        }
        let manifest = Manifest::new(
            options.pack_id.clone(),
            options.version.clone(),
            entries.len(),
            vec![ManifestFile {
                name: "entries.tsv".to_string(),
                sha256: sha256_hex(&tsv),
                bytes: tsv.len() as u64,
            }],
            options.depends.clone(),
            options.license.clone(),
            options.source.clone(),
            options
                .created_at
                .clone()
                .unwrap_or_else(now_rfc3339),
            options.generator.clone(),
        );
        manifest.validate()?;

        let target = pack_path(&self.root, &options.pack_id, &options.version);
        if target.exists() {
            return Err(DictError::AlreadyExists(format!(
                "pack {} version {} already exists at {}",
                options.pack_id,
                options.version,
                target.display()
            )));
        }
        let parent = target
            .parent()
            .ok_or_else(|| DictError::Invalid("pack target has no parent".into()))?
            .to_path_buf();
        fs::create_dir_all(&parent).map_err(DictError::io)?;
        let staging = unique_temp_path(&parent, "import");
        let result = (|| -> Result<()> {
            fs::create_dir(&staging).map_err(DictError::io)?;
            write_synced(&staging.join("entries.tsv"), &tsv)?;
            let manifest_bytes = manifest_json_bytes(&manifest)?;
            write_synced(&staging.join("manifest.json"), &manifest_bytes)?;
            // Verify the staged directory exactly as it will be loaded later.
            verify_pack_dir(&staging, options.limits)?;
            if target.exists() {
                return Err(DictError::AlreadyExists(format!(
                    "pack {} version {} already exists",
                    options.pack_id, options.version
                )));
            }
            fs::rename(&staging, &target).map_err(DictError::io)?;
            sync_dir_best_effort(&parent);
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result?;
        Ok(InstalledPack {
            pack_id: options.pack_id.clone(),
            version: options.version.clone(),
            path: target,
            manifest,
            raw_rows,
            duplicates: duplicates + extra_dups,
        })
    }

    /// Verify a prepared pack directory (manifest + files) and atomically install
    /// it under `packs/<pack_id>/<version>/`.
    pub fn import_pack_dir(
        &self,
        source_dir: &Path,
        limits: Limits,
    ) -> Result<InstalledPack> {
        let verified = verify_pack_dir(source_dir, limits)?;
        let manifest = verified.manifest.clone();
        let target = pack_path(&self.root, &manifest.pack_id, &manifest.version);
        if target.exists() {
            return Err(DictError::AlreadyExists(format!(
                "pack {} version {} already exists",
                manifest.pack_id, manifest.version
            )));
        }
        let parent = target
            .parent()
            .ok_or_else(|| DictError::Invalid("pack target has no parent".into()))?
            .to_path_buf();
        fs::create_dir_all(&parent).map_err(DictError::io)?;
        let staging = unique_temp_path(&parent, "import");
        let result = (|| -> Result<()> {
            fs::create_dir(&staging).map_err(DictError::io)?;
            let manifest_bytes = fs::read(source_dir.join("manifest.json"))
                .map_err(DictError::io)?;
            write_synced(&staging.join("manifest.json"), &manifest_bytes)?;
            for file in &manifest.files {
                let bytes = fs::read(source_dir.join(&file.name)).map_err(DictError::io)?;
                write_synced(&staging.join(&file.name), &bytes)?;
            }
            verify_pack_dir(&staging, limits)?;
            if target.exists() {
                return Err(DictError::AlreadyExists(format!(
                    "pack {} version {} already exists",
                    manifest.pack_id, manifest.version
                )));
            }
            fs::rename(&staging, &target).map_err(DictError::io)?;
            sync_dir_best_effort(&parent);
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result?;
        Ok(InstalledPack {
            pack_id: manifest.pack_id.clone(),
            version: manifest.version.clone(),
            path: target,
            manifest,
            raw_rows: verified.manifest.entries,
            duplicates: 0,
        })
    }

    /// Enable a pack version. Same version re-enable is an idempotent no-op and
    /// does not overwrite the previous snapshot. The pack is verified first;
    /// validation failure leaves state.json untouched.
    pub fn enable(&mut self, pack_id: &str, version: &str) -> Result<State> {
        validate_pack_id(pack_id)?;
        validate_version(version)?;
        let current = load_state(&self.root)?;
        let dir = pack_path(&self.root, pack_id, version);
        verify_pack_dir(&dir, self.limits).map_err(|e| {
            DictError::Manifest(format!(
                "cannot enable {pack_id}/{version}: pack verification failed: {e}"
            ))
        })?;
        if current.enabled.get(pack_id).map(String::as_str) == Some(version) {
            return Ok(current);
        }
        let mut next = current.clone();
        next.enabled.insert(pack_id.to_string(), version.to_string());
        save_state_with_previous(&self.root, &current, &next)?;
        Ok(next)
    }

    /// Enable the lexicographically greatest installed version of a pack.
    pub fn enable_latest(&mut self, pack_id: &str) -> Result<State> {
        validate_pack_id(pack_id)?;
        let base = self.root.join("packs").join(pack_id);
        let mut versions = Vec::new();
        if base.is_dir() {
            for entry in fs::read_dir(&base).map_err(DictError::io)? {
                let entry = entry.map_err(DictError::io)?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || !entry.path().is_dir() {
                    continue;
                }
                if validate_version(&name).is_ok() {
                    versions.push(name);
                }
            }
        }
        versions.sort();
        let version = versions.pop().ok_or_else(|| {
            DictError::NotFound(format!("no installed versions for pack {pack_id}"))
        })?;
        self.enable(pack_id, &version)
    }

    /// Disable a pack. Disabling a pack that is not enabled is an idempotent
    /// no-op and leaves state.json + previous snapshot untouched.
    pub fn disable(&mut self, pack_id: &str) -> Result<State> {
        validate_pack_id(pack_id)?;
        let current = load_state(&self.root)?;
        if !current.enabled.contains_key(pack_id) {
            return Ok(current);
        }
        let mut next = current.clone();
        next.enabled.remove(pack_id);
        save_state_with_previous(&self.root, &current, &next)?;
        Ok(next)
    }

    /// Restore the previous enabled-pack snapshot. The previous state must be
    /// valid JSON with supported schema and every referenced pack must still
    /// verify. On any failure state.json and state.previous.json are untouched.
    pub fn rollback(&mut self) -> Result<State> {
        let prev_path = previous_state_path(&self.root);
        if !prev_path.exists() {
            return Err(DictError::Rollback(
                "no previous state snapshot (state.previous.json) exists".into(),
            ));
        }
        let prev_bytes = fs::read(&prev_path)
            .map_err(|e| DictError::Rollback(format!("cannot read previous state: {e}")))?;
        let prev = State::from_json_bytes(&prev_bytes)
            .map_err(|e| DictError::Rollback(format!("corrupt previous state: {e}")))?;
        for (pack_id, version) in &prev.enabled {
            let dir = pack_path(&self.root, pack_id, version);
            verify_pack_dir(&dir, self.limits).map_err(|e| {
                DictError::Rollback(format!(
                    "previous state references invalid pack {pack_id}/{version}: {e}"
                ))
            })?;
        }
        let canonical = prev.to_json_bytes()?;
        atomic_write(&state_path(&self.root), &canonical)?;
        match fs::remove_file(&prev_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(DictError::Rollback(format!(
                    "state restored but could not remove previous snapshot: {e}"
                )))
            }
        }
        sync_dir_best_effort(&self.root);
        Ok(prev)
    }

    /// Import/replace the separated user dictionary (`user.tsv`). Input is the
    /// common TSV schema; pack_id/pack_version are forced to the reserved `user`
    /// namespace, while reading/surface/pos/cost/freq/source/license are kept.
    /// On any error the existing user.tsv is untouched and packs/state are never
    /// modified.
    pub fn import_user_tsv(&self, input: &Path) -> Result<usize> {
        let bytes = fs::read(input).map_err(DictError::io)?;
        self.import_user_tsv_bytes(&bytes)
    }

    pub fn import_user_tsv_bytes(&self, bytes: &[u8]) -> Result<usize> {
        let parsed = parse_common_tsv(bytes, self.limits)?;
        let mut entries = parsed.entries;
        for entry in &mut entries {
            entry.pack_id = USER_PACK_ID.to_string();
            entry.pack_version = USER_PACK_ID.to_string();
            entry.validate()?;
        }
        let (mut entries, _) = deduplicate(entries);
        if entries.is_empty() {
            return Err(DictError::schema("user dictionary contains no entries"));
        }
        sort_entries(&mut entries);
        let tsv = write_common_tsv(&entries)?;
        if tsv.len() as u64 > self.limits.max_file_bytes {
            return Err(DictError::limit("user.tsv exceeds max_file_bytes"));
        }
        atomic_write(&user_path(&self.root), &tsv)?;
        Ok(entries.len())
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(path).map_err(DictError::io)?;
    file.write_all(bytes).map_err(DictError::io)?;
    file.sync_all().map_err(DictError::io)?;
    Ok(())
}

fn manifest_json_bytes(manifest: &Manifest) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| DictError::Manifest(format!("failed to serialize manifest: {e}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

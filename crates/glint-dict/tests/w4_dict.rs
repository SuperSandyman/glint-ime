use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use glint_dict::entry::{deduplicate, parse_common_tsv};
use glint_dict::{
    atomic_write, convert_mozc_files, convert_mozc_tsv_bytes, verify_pack_dir, CandidateAxes,
    DictError, DictManager, DictionaryCost, Entry, ImportOptions, Limits, ModelScore,
    MozcImportOptions, State, DEFAULT_GENERATOR,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "glint-dict-{label}-{}-{n}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/dict")
}

fn fixture(name: &str) -> PathBuf {
    fixtures().join(name)
}

const HEADER: &str =
    "reading\tsurface\tpos\tcost\tfreq\tsource\tlicense\tpack_id\tpack_version\n";

fn make_tsv(rows: &[&str]) -> Vec<u8> {
    let mut out = String::from(HEADER);
    for row in rows {
        out.push_str(row);
        out.push('\n');
    }
    out.into_bytes()
}

fn import_fixture(root: &Path, pack_id: &str, version: &str) -> glint_dict::InstalledPack {
    let mgr = DictManager::open(root);
    let opts = ImportOptions::new(
        pack_id,
        version,
        "CC0-1.0 (synthetic test fixture)",
        "synthetic:fixture",
    );
    mgr.import_tsv(&fixture("common_valid.tsv"), &opts)
        .expect("fixture import should succeed")
}

fn assert_no_temp_files(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if !dir.exists() {
            continue;
        }
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".tmp-"),
                "leftover temp path {}",
                entry.path().display()
            );
            if entry.path().is_dir() {
                stack.push(entry.path());
            }
        }
    }
}

fn copy_pack(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for name in ["manifest.json", "entries.tsv"] {
        fs::copy(src.join(name), dst.join(name)).unwrap();
    }
}

#[test]
fn normalization_and_dedupe_common_tsv() {
    assert_eq!(glint_dict::normalize_reading("カキ"), "かき");
    assert_eq!(glint_dict::normalize_reading("ｶｷ"), "かき");
    assert_eq!(glint_dict::normalize_reading("ガギ"), "がぎ");
    assert_eq!(glint_dict::normalize_surface("ｶｷ"), "カキ");
    assert_eq!(glint_dict::normalize_surface("ＡＢＣ"), "ABC");

    let bytes = fs::read(fixture("common_valid.tsv")).unwrap();
    let parsed = parse_common_tsv(&bytes, Limits::default()).unwrap();
    assert_eq!(parsed.raw_count, 6);
    assert_eq!(parsed.duplicates, 2);
    assert_eq!(parsed.entries.len(), 4);

    let k柿 = parsed
        .entries
        .iter()
        .find(|e| e.surface == "柿" && e.source == "synthetic:common")
        .unwrap();
    assert_eq!(k柿.reading, "かき");
    assert_eq!(k柿.cost, 20, "lower cost duplicate must win");
    assert_eq!(k柿.freq, Some(200));
    assert_eq!(k柿.license, "CC0-1.0 (synthetic test fixture)");

    let k牡蠣 = parsed
        .entries
        .iter()
        .find(|e| e.surface == "牡蠣" && e.source == "synthetic:common")
        .unwrap();
    assert_eq!(k牡蠣.cost, 5, "halfwidth katakana reading dedupes after NFKC/kana fold");
    assert_eq!(k牡蠣.reading, "かき");

    let other = parsed
        .entries
        .iter()
        .find(|e| e.source == "other:source")
        .unwrap();
    assert_eq!(other.cost, 1, "same reading/surface/pos but different source is distinct");
}

#[test]
fn tsv_rejects_bad_schema_utf8_and_limits() {
    let bad_schema = fs::read(fixture("common_schema_bad.tsv")).unwrap();
    assert!(matches!(
        parse_common_tsv(&bad_schema, Limits::default()),
        Err(DictError::Schema(_))
    ));

    let bad_utf8 = fs::read(fixture("common_invalid_utf8.tsv")).unwrap();
    assert!(matches!(
        parse_common_tsv(&bad_utf8, Limits::default()),
        Err(DictError::Utf8(_))
    ));

    let valid = fs::read(fixture("common_valid.tsv")).unwrap();
    let tiny_entries = Limits {
        max_entries: 2,
        ..Limits::default()
    };
    assert!(matches!(
        parse_common_tsv(&valid, tiny_entries),
        Err(DictError::Limit(_))
    ));
    let tiny_lines = Limits {
        max_line_bytes: 20,
        ..Limits::default()
    };
    assert!(matches!(
        parse_common_tsv(&valid, tiny_lines),
        Err(DictError::Limit(_))
    ));

    let bad_cost = make_tsv(&["かき\t柿\t名詞\tnot-int\t\tbad\tCC0\tsample\t1"]);
    assert!(matches!(
        parse_common_tsv(&bad_cost, Limits::default()),
        Err(DictError::Schema(_))
    ));
    let bad_freq = make_tsv(&["かき\t柿\t名詞\t1\txx\tbad\tCC0\tsample\t1"]);
    assert!(matches!(
        parse_common_tsv(&bad_freq, Limits::default()),
        Err(DictError::Schema(_))
    ));
    let blank = format!("{HEADER}\n\nかき\t柿\t名詞\t1\t\tbad\tCC0\tsample\t1\n");
    assert!(matches!(
        parse_common_tsv(blank.as_bytes(), Limits::default()),
        Err(DictError::Schema(_))
    ));
    let empty = HEADER.as_bytes();
    assert!(matches!(
        parse_common_tsv(empty, Limits::default()),
        Err(DictError::Schema(_))
    ));
}

#[test]
fn manifest_and_import_pack_atomic() {
    let tmp = TempDir::new("import");
    let root = tmp.path();
    let installed = import_fixture(root, "sample", "1");
    let m = &installed.manifest;
    assert_eq!(m.schema_version, 1);
    assert_eq!(m.pack_id, "sample");
    assert_eq!(m.version, "1");
    assert_eq!(m.entries, 4);
    assert_eq!(m.files.len(), 1);
    assert_eq!(m.files[0].name, "entries.tsv");
    assert!(m.depends.is_empty());
    assert_eq!(m.license, "CC0-1.0 (synthetic test fixture)");
    assert_eq!(m.source, "synthetic:fixture");
    assert!(!m.created_at.is_empty());
    assert_eq!(m.generator, DEFAULT_GENERATOR);

    let pack_dir = installed.path.clone();
    assert_eq!(pack_dir, root.join("packs/sample/1"));
    let tsv_bytes = fs::read(pack_dir.join("entries.tsv")).unwrap();
    assert_eq!(m.files[0].bytes, tsv_bytes.len() as u64);
    assert_eq!(
        m.files[0].sha256,
        glint_dict::manifest::sha256_hex(&tsv_bytes)
    );
    let manifest_json: glint_dict::Manifest =
        serde_json::from_slice(&fs::read(pack_dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(&manifest_json, m);
    verify_pack_dir(&pack_dir, Limits::default()).unwrap();
    assert_no_temp_files(root);

    let mgr = DictManager::open(root);
    let opts = ImportOptions::new("sample", "1", "CC0-1.0 (synthetic test fixture)", "synthetic:fixture");
    let before = fs::read(pack_dir.join("entries.tsv")).unwrap();
    let err = mgr.import_tsv(&fixture("common_valid.tsv"), &opts).unwrap_err();
    assert!(matches!(err, DictError::AlreadyExists(_)));
    assert_eq!(before, fs::read(pack_dir.join("entries.tsv")).unwrap());

    let bad = mgr.import_tsv(&fixture("common_invalid_utf8.tsv"), &opts).unwrap_err();
    assert!(matches!(bad, DictError::Utf8(_)));
    assert_no_temp_files(root);

    let limited_opts = ImportOptions::new("limitpack", "1", "CC0-1.0", "synthetic:fixture")
        .with_limits(Limits {
            max_entries: 2,
            ..Limits::default()
        });
    let limited = mgr.import_tsv(&fixture("common_valid.tsv"), &limited_opts).unwrap_err();
    assert!(matches!(limited, DictError::Limit(_)));
    assert!(!root.join("packs/limitpack/1").exists());
    assert_no_temp_files(root);
}

#[test]
fn enable_disable_multiple_packs_lookup_cost_order_and_source() {
    let tmp = TempDir::new("multi");
    let root = tmp.path();
    let mgr = DictManager::open(root);
    let pack_a = make_tsv(&[
        "かき\t柿\t名詞\t100\t\tsource:a\tCC0\ta\t1",
        "かき\t牡蠣\t名詞\t20\t\tsource:a\tCC0\ta\t1",
    ]);
    let pack_b = make_tsv(&[
        "かき\t柿\t名詞\t50\t\tsource:b\tCC0\tb\t1",
        "かき\t牡蠣\t名詞\t10\t\tsource:b\tCC0\tb\t1",
    ]);
    let opts_a = ImportOptions::new("a", "1", "CC0", "synthetic:a");
    let opts_b = ImportOptions::new("b", "1", "CC0", "synthetic:b");
    mgr.import_tsv_bytes(&pack_a, &opts_a).unwrap();
    mgr.import_tsv_bytes(&pack_b, &opts_b).unwrap();

    let mut manager = DictManager::open(root);
    let st = manager.enable("a", "1").unwrap();
    assert_eq!(st.enabled.get("a").map(String::as_str), Some("1"));
    let st = manager.enable("b", "1").unwrap();
    assert_eq!(st.enabled.len(), 2);
    let s1 = fs::read(root.join("state.json")).unwrap();
    let p1 = fs::read(root.join("state.previous.json")).unwrap();
    // Double enable must not duplicate nor overwrite previous snapshot.
    let st = manager.enable("b", "1").unwrap();
    assert_eq!(st.enabled.len(), 2);
    assert_eq!(s1, fs::read(root.join("state.json")).unwrap());
    assert_eq!(p1, fs::read(root.join("state.previous.json")).unwrap());
    assert_no_temp_files(root);

    let entries = manager.lookup("カキ").unwrap();
    assert_eq!(entries.len(), 4);
    let costs: Vec<i32> = entries.iter().map(|e| e.cost).collect();
    assert_eq!(costs, vec![10, 20, 50, 100]);
    assert_eq!(entries[0].source, "source:b");
    assert_eq!(entries[1].source, "source:a");
    assert_eq!(entries[2].source, "source:b");
    assert_eq!(entries[3].source, "source:a");
    assert!(entries.iter().all(|e| e.pack_id == "a" || e.pack_id == "b"));
    assert!(entries.iter().all(|e| e.pack_version == "1"));

    // Disabling a pack atomically removes only that pack and snapshots previous.
    let st = manager.disable("a").unwrap();
    assert_eq!(st.enabled.len(), 1);
    assert!(st.enabled.contains_key("b"));
    let prev = State::from_json_bytes(&fs::read(root.join("state.previous.json")).unwrap()).unwrap();
    assert_eq!(prev.enabled.len(), 2);
    let after_a = fs::read(root.join("state.json")).unwrap();
    let prev_a = fs::read(root.join("state.previous.json")).unwrap();
    // Disabling unknown/not-enabled pack is an idempotent no-op.
    let st = manager.disable("a").unwrap();
    assert_eq!(st.enabled.len(), 1);
    let st = manager.disable("missing").unwrap();
    assert_eq!(st.enabled.len(), 1);
    assert_eq!(after_a, fs::read(root.join("state.json")).unwrap());
    assert_eq!(prev_a, fs::read(root.join("state.previous.json")).unwrap());

    let entries = manager.lookup("かき").unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.pack_id == "b"));
    let st = manager.disable("b").unwrap();
    assert!(st.enabled.is_empty());
    assert!(manager.lookup("かき").unwrap().is_empty());
    assert_no_temp_files(root);
}

#[test]
fn invalid_or_tampered_packs_are_rejected_without_state_change() {
    let tmp = TempDir::new("tamper");
    let root = tmp.path();
    let mut mgr = DictManager::open(root);
    let pack_a = make_tsv(&["かき\t柿\t名詞\t10\t\tsource:a\tCC0\ta\t1"]);
    mgr.import_tsv_bytes(&pack_a, &ImportOptions::new("a", "1", "CC0", "src"))
        .unwrap();
    mgr.enable("a", "1").unwrap();
    let state_before = fs::read(root.join("state.json")).unwrap();
    let prev_before = fs::read(root.join("state.previous.json")).unwrap();

    let pack_b = make_tsv(&["かき\t牡蠣\t名詞\t5\t\tsource:b\tCC0\tb\t1"]);
    mgr.import_tsv_bytes(&pack_b, &ImportOptions::new("b", "1", "CC0", "src"))
        .unwrap();

    // 1) hash mismatch on entries.tsv
    let entries_path = root.join("packs/b/1/entries.tsv");
    let original = fs::read(&entries_path).unwrap();
    let mut tampered = original.clone();
    tampered.push(b'X');
    fs::write(&entries_path, &tampered).unwrap();
    assert!(matches!(mgr.enable("b", "1"), Err(DictError::Manifest(_))));
    assert_eq!(state_before, fs::read(root.join("state.json")).unwrap());
    assert_eq!(prev_before, fs::read(root.join("state.previous.json")).unwrap());
    fs::write(&entries_path, &original).unwrap();

    // 2) corrupt manifest JSON (fixture)
    let manifest_path = root.join("packs/b/1/manifest.json");
    let original_manifest = fs::read(&manifest_path).unwrap();
    fs::write(&manifest_path, fs::read(fixture("manifest_corrupt.json")).unwrap()).unwrap();
    assert!(matches!(
        verify_pack_dir(&root.join("packs/b/1"), Limits::default()),
        Err(DictError::Manifest(_))
    ));
    assert!(matches!(mgr.enable("b", "1"), Err(DictError::Manifest(_))));
    assert_eq!(state_before, fs::read(root.join("state.json")).unwrap());
    fs::write(&manifest_path, &original_manifest).unwrap();

    // 3) unknown schema_version (fixture)
    fs::write(
        &manifest_path,
        fs::read(fixture("manifest_unknown_schema.json")).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        verify_pack_dir(&root.join("packs/b/1"), Limits::default()),
        Err(DictError::Manifest(_))
    ));
    assert!(matches!(mgr.enable("b", "1"), Err(DictError::Manifest(_))));
    assert_eq!(state_before, fs::read(root.join("state.json")).unwrap());
    fs::write(&manifest_path, &original_manifest).unwrap();

    // 4) manifest entries count mismatch
    let mut manifest: glint_dict::Manifest =
        serde_json::from_slice(&original_manifest).unwrap();
    manifest.entries = 2;
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(matches!(
        mgr.enable("b", "1"),
        Err(DictError::Manifest(_))
    ));
    assert_eq!(state_before, fs::read(root.join("state.json")).unwrap());
    fs::write(&manifest_path, &original_manifest).unwrap();

    // 5) path traversal in manifest file name
    let mut manifest: glint_dict::Manifest =
        serde_json::from_slice(&original_manifest).unwrap();
    manifest.files[0].name = "../escape.tsv".to_string();
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(matches!(
        mgr.enable("b", "1"),
        Err(DictError::Manifest(_))
    ));
    fs::write(&manifest_path, &original_manifest).unwrap();

    // 6) missing pack
    assert!(matches!(
        mgr.enable("no-such-pack", "1"),
        Err(DictError::Manifest(_)) | Err(DictError::NotFound(_))
    ));
    assert_eq!(state_before, fs::read(root.join("state.json")).unwrap());
    assert_no_temp_files(root);

    // Valid pack B still enables after restores.
    mgr.enable("b", "1").unwrap();
    assert_eq!(mgr.state().unwrap().enabled.len(), 2);
}

#[test]
fn rollback_restores_previous_and_rejects_bad_previous() {
    let tmp = TempDir::new("rollback");
    let root = tmp.path();
    let mut mgr = DictManager::open(root);
    let v1 = make_tsv(&["かき\t柿\t名詞\t10\t\tsource:v1\tCC0\ta\t1"]);
    let v2 = make_tsv(&["かき\t柿\t名詞\t5\t\tsource:v2\tCC0\ta\t2"]);
    mgr.import_tsv_bytes(&v1, &ImportOptions::new("a", "1", "CC0", "src/v1"))
        .unwrap();
    mgr.import_tsv_bytes(&v2, &ImportOptions::new("a", "2", "CC0", "src/v2"))
        .unwrap();

    mgr.enable("a", "1").unwrap();
    let previous_empty = State::from_json_bytes(&fs::read(root.join("state.previous.json")).unwrap()).unwrap();
    assert!(previous_empty.enabled.is_empty());

    let st = mgr.enable("a", "2").unwrap();
    assert_eq!(st.enabled.get("a").map(String::as_str), Some("2"));
    assert_eq!(mgr.lookup("かき").unwrap()[0].pack_version, "2");
    assert_eq!(mgr.lookup("かき").unwrap()[0].cost, 5);

    let restored = mgr.rollback().unwrap();
    assert_eq!(restored.enabled.get("a").map(String::as_str), Some("1"));
    assert!(!root.join("state.previous.json").exists());
    let entries = mgr.lookup("かき").unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].pack_version, "1");
    assert_eq!(entries[0].cost, 10);
    verify_pack_dir(&root.join("packs/a/1"), Limits::default()).unwrap();

    // No previous snapshot -> error, state unchanged.
    let state_before = fs::read(root.join("state.json")).unwrap();
    let err = mgr.rollback().unwrap_err();
    assert!(matches!(err, DictError::Rollback(_)));
    assert_eq!(state_before, fs::read(root.join("state.json")).unwrap());

    // Previous state with corrupt JSON -> rejected, current state untouched.
    mgr.enable("a", "2").unwrap();
    let current = fs::read(root.join("state.json")).unwrap();
    fs::write(
        root.join("state.previous.json"),
        fs::read(fixture("manifest_corrupt.json")).unwrap(),
    )
    .unwrap();
    let bad_prev = fs::read(root.join("state.previous.json")).unwrap();
    let err = mgr.rollback().unwrap_err();
    assert!(matches!(err, DictError::Rollback(_)));
    assert_eq!(current, fs::read(root.join("state.json")).unwrap());
    assert_eq!(bad_prev, fs::read(root.join("state.previous.json")).unwrap());

    // Previous state references missing pack version -> rejected, state untouched.
    fs::write(
        root.join("state.previous.json"),
        serde_json::to_vec(&State {
            schema_version: 1,
            enabled: [("a".to_string(), "9".to_string())]
                .into_iter()
                .collect(),
        })
        .unwrap(),
    )
    .unwrap();
    let err = mgr.rollback().unwrap_err();
    assert!(matches!(err, DictError::Rollback(_)));
    assert_eq!(current, fs::read(root.join("state.json")).unwrap());

    // Previous state with unknown schema -> rejected.
    fs::write(
        root.join("state.previous.json"),
        br#"{"schema_version":99,"enabled":{}}"#,
    )
    .unwrap();
    assert!(matches!(mgr.rollback(), Err(DictError::Rollback(_))));
    assert_eq!(current, fs::read(root.join("state.json")).unwrap());
    assert_no_temp_files(root);
}

#[test]
fn user_dictionary_separated_and_corruption_isolated() {
    let tmp = TempDir::new("user");
    let root = tmp.path();
    let mgr = DictManager::open(root);
    let pack = make_tsv(&[
        "かき\t柿\t名詞\t20\t\tsource:pack\tCC0\ta\t1",
        "かき\t牡蠣\t名詞\t100\t\tsource:pack\tCC0\ta\t1",
    ]);
    mgr.import_tsv_bytes(&pack, &ImportOptions::new("a", "1", "CC0", "src"))
        .unwrap();
    let mut manager = DictManager::open(root);
    manager.enable("a", "1").unwrap();

    let count = manager.import_user_tsv(&fixture("user_sample.tsv")).unwrap();
    assert_eq!(count, 2);
    assert!(root.join("user.tsv").exists());
    assert!(!root.join("packs/user").exists());

    let dict = manager.load().unwrap();
    assert!(dict.user_error().is_none());
    let all = dict.lookup("カキ");
    assert_eq!(all.len(), 4);
    // User tier is first, cost ascending within the user tier, separate namespace.
    assert_eq!(all[0].pack_id, "user");
    assert_eq!(all[0].pack_version, "user");
    assert_eq!(all[0].surface, "牡蠣(ユーザー)");
    assert_eq!(all[0].cost, 10);
    assert_eq!(all[0].source, "user:personal");
    assert_eq!(all[1].cost, 500);
    assert_eq!(all[1].pack_id, "user");
    assert_eq!(all[2].pack_id, "a");
    assert_eq!(all[2].cost, 20);
    assert_eq!(all[3].pack_id, "a");
    assert_eq!(all[3].cost, 100);
    assert_eq!(dict.lookup_user("かき").len(), 2);
    assert_eq!(dict.lookup_packs("かき").len(), 2);

    // Reserve the user namespace: packs cannot be named "user".
    let bad_pack = make_tsv(&["かき\t柿\t名詞\t1\t\tsource:x\tCC0\tuser\t1"]);
    assert!(matches!(
        mgr.import_tsv_bytes(&bad_pack, &ImportOptions::new("user", "1", "CC0", "src")),
        Err(DictError::Invalid(_))
    ));

    // Invalid user import leaves existing user.tsv, state and packs untouched.
    let state_before = fs::read(root.join("state.json")).unwrap();
    let user_before = fs::read(root.join("user.tsv")).unwrap();
    assert!(matches!(
        manager.import_user_tsv(&fixture("common_invalid_utf8.tsv")),
        Err(DictError::Utf8(_))
    ));
    assert_eq!(user_before, fs::read(root.join("user.tsv")).unwrap());
    assert_eq!(state_before, fs::read(root.join("state.json")).unwrap());
    assert!(matches!(
        manager.import_user_tsv(&fixture("common_schema_bad.tsv")),
        Err(DictError::Schema(_))
    ));
    assert_eq!(user_before, fs::read(root.join("user.tsv")).unwrap());

    // Corrupt user.tsv on disk must not prevent packs from loading.
    fs::write(
        root.join("user.tsv"),
        fs::read(fixture("common_invalid_utf8.tsv")).unwrap(),
    )
    .unwrap();
    let dict = manager.load().unwrap();
    assert!(dict.user_error().is_some());
    assert!(dict.lookup_user("かき").is_empty());
    let packs_only = dict.lookup("かき");
    assert_eq!(packs_only.len(), 2);
    assert!(packs_only.iter().all(|e| e.pack_id == "a"));
    assert_eq!(manager.lookup("かき").unwrap().len(), 2);

    // Valid TSV but wrong namespace is rejected for the user tier only.
    fs::write(root.join("user.tsv"), &pack).unwrap();
    let dict = manager.load().unwrap();
    assert!(dict.user_error().is_some());
    assert_eq!(dict.lookup("かき").len(), 2);
    assert!(dict.lookup("かき").iter().all(|e| e.pack_id == "a"));
    assert_no_temp_files(root);
}

#[test]
fn corrupt_state_json_is_rejected_without_mutation() {
    let tmp = TempDir::new("state");
    let root = tmp.path();
    let mut mgr = DictManager::open(root);
    let pack = make_tsv(&["かき\t柿\t名詞\t10\t\tsource:a\tCC0\ta\t1"]);
    mgr.import_tsv_bytes(&pack, &ImportOptions::new("a", "1", "CC0", "src"))
        .unwrap();
    mgr.enable("a", "1").unwrap();
    let corrupt = fs::read(fixture("manifest_corrupt.json")).unwrap();
    fs::write(root.join("state.json"), &corrupt).unwrap();

    assert!(matches!(mgr.state(), Err(DictError::State(_))));
    assert!(matches!(mgr.load(), Err(DictError::State(_))));
    assert!(matches!(mgr.lookup("かき"), Err(DictError::State(_))));
    assert!(matches!(mgr.enable("a", "1"), Err(DictError::State(_))));
    assert!(matches!(mgr.disable("a"), Err(DictError::State(_))));
    assert_eq!(corrupt, fs::read(root.join("state.json")).unwrap());
    assert_no_temp_files(root);
}

#[test]
fn import_pack_dir_verifies_and_installs_atomically() {
    let tmp1 = TempDir::new("packdir-src");
    let installed = import_fixture(tmp1.path(), "sample", "1");
    let source_pack = installed.path.clone();

    let tmp2 = TempDir::new("packdir-dst");
    let root = tmp2.path();
    let mgr = DictManager::open(root);
    let installed2 = mgr
        .import_pack_dir(&source_pack, Limits::default())
        .unwrap();
    assert_eq!(installed2.manifest, installed.manifest);
    let mut m = DictManager::open(root);
    m.enable("sample", "1").unwrap();
    let entries = m.lookup("かき").unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].cost, 1);
    assert_no_temp_files(root);

    // Tampered copies are rejected and nothing is installed.
    let tamper_root = TempDir::new("packdir-tamper");
    let dst = tamper_root.path().join("candidate");

    copy_pack(&source_pack, &dst);
    fs::write(dst.join("entries.tsv"), b"tampered").unwrap();
    let err = mgr.import_pack_dir(&dst, Limits::default()).unwrap_err();
    assert!(matches!(err, DictError::Manifest(_)));
    assert!(!root.join("packs/sample/2").exists());

    copy_pack(&source_pack, &dst);
    let manifest_path = dst.join("manifest.json");
    let mut manifest: glint_dict::Manifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.files[0].bytes += 1;
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(matches!(
        mgr.import_pack_dir(&dst, Limits::default()),
        Err(DictError::Manifest(_))
    ));

    copy_pack(&source_pack, &dst);
    let mut manifest: glint_dict::Manifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.entries = 999;
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(matches!(
        mgr.import_pack_dir(&dst, Limits::default()),
        Err(DictError::Manifest(_))
    ));

    copy_pack(&source_pack, &dst);
    fs::remove_file(dst.join("entries.tsv")).unwrap();
    assert!(matches!(
        mgr.import_pack_dir(&dst, Limits::default()),
        Err(DictError::Manifest(_))
    ));

    copy_pack(&source_pack, &dst);
    fs::write(
        manifest_path.clone(),
        fs::read(fixture("manifest_corrupt.json")).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        mgr.import_pack_dir(&dst, Limits::default()),
        Err(DictError::Manifest(_))
    ));

    copy_pack(&source_pack, &dst);
    fs::write(
        manifest_path.clone(),
        fs::read(fixture("manifest_unknown_schema.json")).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        mgr.import_pack_dir(&dst, Limits::default()),
        Err(DictError::Manifest(_))
    ));
    assert_no_temp_files(root);
}

#[test]
fn mozc_importer_converts_fixture_and_rejects_malformed_input() {
    let bytes = fs::read(fixture("mozc_sample.tsv")).unwrap();
    let opts = MozcImportOptions::new(
        "mozc-fixture",
        "1",
        "CC0-1.0 (synthetic test fixture)",
        "synthetic:mozc-fixture",
    );
    let conv = convert_mozc_tsv_bytes(&bytes, &opts).unwrap();
    assert_eq!(conv.raw_rows, 5);
    assert_eq!(conv.duplicates, 2);
    assert_eq!(conv.entries.len(), 3);
    assert!(conv.entries.iter().all(|e| e.reading == "かき"));
    assert!(conv.entries.iter().all(|e| e.freq.is_none()));
    assert!(conv
        .entries
        .iter()
        .all(|e| e.source == "synthetic:mozc-fixture"
            && e.license == "CC0-1.0 (synthetic test fixture)"
            && e.pack_id == "mozc-fixture"
            && e.pack_version == "1"));

    let kaki_1841 = conv
        .entries
        .iter()
        .find(|e| e.surface == "柿" && e.pos == "mozc:1841:1841")
        .unwrap();
    assert_eq!(kaki_1841.cost, 10);
    let kaki_1842 = conv
        .entries
        .iter()
        .find(|e| e.surface == "柿" && e.pos == "mozc:1842:1842")
        .unwrap();
    assert_eq!(kaki_1842.cost, 80);
    let oyster = conv
        .entries
        .iter()
        .find(|e| e.surface == "牡蠣")
        .unwrap();
    assert_eq!(oyster.cost, 5);
    assert_eq!(oyster.pos, "mozc:1841:1841");

    let via_files = convert_mozc_files(&[fixture("mozc_sample.tsv")], &opts).unwrap();
    assert_eq!(via_files.raw_rows, conv.raw_rows);
    assert_eq!(via_files.entries, conv.entries);

    assert!(matches!(
        convert_mozc_tsv_bytes(&fs::read(fixture("mozc_bad_numeric.tsv")).unwrap(), &opts),
        Err(DictError::Schema(_))
    ));
    assert!(matches!(
        convert_mozc_tsv_bytes(&fs::read(fixture("mozc_too_few_columns.tsv")).unwrap(), &opts),
        Err(DictError::Schema(_))
    ));
    assert!(matches!(
        convert_mozc_tsv_bytes(&fs::read(fixture("mozc_invalid_utf8.tsv")).unwrap(), &opts),
        Err(DictError::Utf8(_))
    ));
    let limited = MozcImportOptions::new("mozc", "1", "CC0", "src").with_limits(Limits {
        max_entries: 4,
        ..Limits::default()
    });
    assert!(matches!(
        convert_mozc_tsv_bytes(&bytes, &limited),
        Err(DictError::Limit(_))
    ));

    // Converted entries import into the shared pack store and lookup works.
    let tmp = TempDir::new("mozc-store");
    let root = tmp.path();
    let mgr = DictManager::open(root);
    let installed = mgr
        .import_entries(
            conv.entries,
            &opts.to_import_options(),
            conv.raw_rows,
            conv.duplicates,
        )
        .unwrap();
    assert_eq!(installed.manifest.entries, 3);
    let mut manager = DictManager::open(root);
    manager.enable("mozc-fixture", "1").unwrap();
    let found = manager.lookup("カキ").unwrap();
    assert_eq!(found.iter().map(|e| e.cost).collect::<Vec<_>>(), vec![5, 10, 80]);
    assert!(found.iter().all(|e| e.source == "synthetic:mozc-fixture"));
    assert_no_temp_files(root);
}

#[test]
fn dictionary_cost_and_model_score_axes_are_separate() {
    let mut axes = CandidateAxes::new(42).with_model_score(-1.25).with_history_adjustment(0.5);
    assert_eq!(axes.dict_cost, DictionaryCost(42));
    assert_eq!(axes.model_score, Some(ModelScore(-1.25)));
    assert_eq!(axes.history_adjustment, Some(0.5));
    assert!(DictionaryCost(10) < DictionaryCost(20));
    assert!(ModelScore(0.9) > ModelScore(0.1));
    axes.model_score = Some(ModelScore(99.0));
    assert_eq!(axes.dict_cost, DictionaryCost(42), "model score cannot alter dict cost");

    // Lookup ordering is purely cost-based; hypothetical model scores do not
    // participate in dictionary ordering or storage.
    let mut entries = vec![
        Entry {
            reading: "かき".into(),
            surface: "柿".into(),
            pos: "名詞".into(),
            cost: 30,
            freq: None,
            source: "s".into(),
            license: "CC0".into(),
            pack_id: "a".into(),
            pack_version: "1".into(),
        },
        Entry {
            reading: "かき".into(),
            surface: "牡蠣".into(),
            pos: "名詞".into(),
            cost: 10,
            freq: None,
            source: "s".into(),
            license: "CC0".into(),
            pack_id: "a".into(),
            pack_version: "1".into(),
        },
    ];
    let (deduped, dups) = deduplicate(entries.split_off(0));
    assert_eq!(dups, 0);
    let _model_scores = [99.0_f64, -5.0_f64];
    let tmp = TempDir::new("axes");
    let root = tmp.path();
    let mgr = DictManager::open(root);
    mgr.import_entries(
        deduped,
        &ImportOptions::new("a", "1", "CC0", "src"),
        2,
        0,
    )
    .unwrap();
    let mut manager = DictManager::open(root);
    manager.enable("a", "1").unwrap();
    let found = manager.lookup("かき").unwrap();
    assert_eq!(found.iter().map(|e| e.cost).collect::<Vec<_>>(), vec![10, 30]);
}

#[test]
fn atomic_write_replaces_without_leftover_temps() {
    let tmp = TempDir::new("atomic");
    let path = tmp.path().join("nested/state.json");
    atomic_write(&path, b"first").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"first");
    atomic_write(&path, b"second").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"second");
    assert_no_temp_files(tmp.path());
}

#[test]
fn user_state_schema_roundtrip() {
    let mut state = State::empty();
    state.enabled.insert("a".into(), "1".into());
    let bytes = state.to_json_bytes().unwrap();
    let parsed = State::from_json_bytes(&bytes).unwrap();
    assert_eq!(state, parsed);
    assert!(State::from_json_bytes(br#"{"schema_version":2,"enabled":{}}"#).is_err());
    assert!(State::from_json_bytes(br#"{"schema_version":1,"enabled":{"user":"1"}}"#).is_err());
}

#[test]
fn manifest_depends_preserved_and_partial_entries_rejected() {
    let tmp = TempDir::new("depends");
    let root = tmp.path();
    let mgr = DictManager::open(root);
    let bytes = make_tsv(&["かき\t柿\t名詞\t10\t\tsource:a\tCC0\ta\t1"]);
    let opts = ImportOptions::new("a", "1", "CC0", "src")
        .with_depends(vec!["base-pack".to_string(), "base-pack@1".to_string()]);
    let installed = mgr.import_tsv_bytes(&bytes, &opts).unwrap();
    assert_eq!(installed.manifest.depends, vec!["base-pack", "base-pack@1"]);

    let mut bad_opts = ImportOptions::new("b", "1", "CC0", "src");
    bad_opts.depends = vec!["bad\ndep".to_string()];
    assert!(matches!(
        mgr.import_tsv_bytes(&bytes, &bad_opts),
        Err(DictError::Invalid(_))
    ));

    // Partially written/truncated entries.tsv, even with an internally
    // consistent manifest hash/bytes/entries, is rejected as schema invalid.
    let tmp_dst = TempDir::new("partial");
    let dst = tmp_dst.path().join("candidate");
    copy_pack(&installed.path, &dst);
    let partial = format!("{HEADER}かき\t柿"); // header + truncated row, no newline
    fs::write(dst.join("entries.tsv"), partial.as_bytes()).unwrap();
    let manifest_path = dst.join("manifest.json");
    let mut manifest: glint_dict::Manifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.files[0].bytes = partial.len() as u64;
    manifest.files[0].sha256 = glint_dict::manifest::sha256_hex(partial.as_bytes());
    manifest.entries = 1;
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(matches!(
        verify_pack_dir(&dst, Limits::default()),
        Err(DictError::Manifest(_))
    ));
    assert_no_temp_files(root);
}

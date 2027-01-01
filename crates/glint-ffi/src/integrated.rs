//! Process-wide read-only assets. Input, context and generations stay per session.
use glint_core::{
    config::{default_data_dir, Config},
    conversion::ConversionAdapter,
    dictionary::{DictionaryEntry, DictionaryLookup},
    history::History,
    runtime::Work,
    session::Session,
    types::{Candidate, ConversionError, ConversionRequest},
    typo::{TypoDecision, TypoEngine, TypoResult, TypoSuggestion},
};

use glint_mitsume::{GlintMitsume, ModelSpec};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, TryLockError, Weak,
    },
    time::SystemTime,
};

fn try_lock_unpoisoned<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

// Explicit conversions first, newest submission first within each class.
struct Model {
    engine: Mutex<GlintMitsume>,
    waiting: Mutex<std::collections::BTreeSet<(bool, std::cmp::Reverse<u64>)>>,
    wake: std::sync::Condvar,
}
impl Model {
    fn with_engine<T>(
        &self,
        convert: impl FnOnce(&mut GlintMitsume) -> Result<T, ConversionError>,
    ) -> Result<T, ConversionError> {
        let mut engine = super::lock_unpoisoned(&self.engine);
        // Catch inside the guard's critical section: the guard itself stays
        // outside the unwind, so a panicking inference cannot poison it.
        catch_unwind(AssertUnwindSafe(|| convert(&mut engine)))
            .unwrap_or_else(|_| Err(ConversionError::Failed("mitsume conversion panicked".into())))
    }

    fn run<T>(
        &self,
        work: &Work,
        convert: impl FnOnce(&mut GlintMitsume) -> Result<T, ConversionError>,
    ) -> Result<T, ConversionError> {
        let ticket = (work.live, std::cmp::Reverse(work.serial));
        let mut waiting = super::lock_unpoisoned(&self.waiting);
        waiting.insert(ticket);
        while work.valid() {
            if waiting.first() == Some(&ticket) {
                if let Some(mut engine) = try_lock_unpoisoned(&self.engine) {
                    waiting.remove(&ticket);
                    drop(waiting);
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        if work.valid() {
                            convert(&mut engine)
                        } else {
                            Err(ConversionError::DeadlineExceeded)
                        }
                    }))
                    .unwrap_or_else(|_| {
                        Err(ConversionError::Failed("mitsume conversion panicked".into()))
                    });
                    drop(engine);
                    self.wake.notify_all();
                    return result;
                }
            }
            // Cancellation comes from a different session-local lock.
            waiting = self
                .wake
                .wait_timeout(waiting, std::time::Duration::from_millis(3))
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        waiting.remove(&ticket);
        self.wake.notify_all();
        Err(ConversionError::DeadlineExceeded)
    }
}
static MODELS: Mutex<Vec<(ModelSpec, Weak<Model>)>> = Mutex::new(Vec::new());

struct Backend {
    model: Arc<Model>,
    corrector: Option<Arc<glint_typo::TypoEngine>>,
}

fn shared_model(config: &Config) -> Arc<Model> {
    let spec = ModelSpec::resolve_for(
        &config.model_id,
        &config.model_lib_path,
        &config.model_dir,
        config.model_threads,
        config.model_lm_quant,
    );
    let mut models = super::lock_unpoisoned(&MODELS);
    models.retain(|(_, m)| m.upgrade().is_some());
    let model = models
        .iter()
        .find(|(s, _)| s == &spec)
        .and_then(|(_, m)| m.upgrade())
        .unwrap_or_else(|| {
            let m = Arc::new(Model {
                engine: Mutex::new(GlintMitsume::new(spec.clone())),
                waiting: Default::default(),
                wake: Default::default(),
            });
            models.push((spec, Arc::downgrade(&m)));
            m
        });
    model
}

pub(super) fn backend(config: &Config) -> Box<dyn ConversionAdapter> {
    Box::new(Backend {
        model: shared_model(config),
        corrector: corrector(config),
    })
}

fn corrector(config: &Config) -> Option<Arc<glint_typo::TypoEngine>> {
    type Cache = (PathBuf, f64, f64, Arc<glint_typo::TypoEngine>);
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let root = default_data_dir().join("typo");
    if !root.is_dir() {
        return None;
    }
    let mut cache = super::lock_unpoisoned(&CACHE);
    if let Some((path, auto, show, model)) = &*cache {
        if path == &root && *auto == config.typo_auto && *show == config.typo_show {
            return Some(model.clone());
        }
    }
    let settings = glint_typo::TypoConfig {
        auto_threshold: config.typo_auto,
        show_threshold: config.typo_show,
        ..Default::default()
    };
    let engine = Arc::new(
        glint_typo::TypoEngine::from_files(
            &root.join("dictionary-40k-ja.json"),
            &root.join("model-b-lightgbm.txt"),
            settings,
        )
        .map_err(|e| eprintln!("glint: typo correction disabled: {e}"))
        .ok()?,
    );
    *cache = Some((root, config.typo_auto, config.typo_show, engine.clone()));
    Some(engine)
}

impl ConversionAdapter for Backend {
    fn name(&self) -> &str {
        "mitsume"
    }
    fn convert(&mut self, r: &ConversionRequest) -> Result<Vec<Candidate>, ConversionError> {
        self.model.with_engine(|engine| engine.convert(r))
    }
    fn convert_live(&mut self, r: &ConversionRequest) -> Result<Vec<Candidate>, ConversionError> {
        self.model.with_engine(|engine| engine.convert_live(r))
    }
    fn convert_pending(
        &mut self,
        r: &ConversionRequest,
        work: &Work,
    ) -> Result<Vec<Candidate>, ConversionError> {
        self.model.run(work, |engine| {
            if work.live {
                engine.convert_live(r)
            } else {
                engine.convert(r)
            }
        })
    }
    fn correct(&self, r: &ConversionRequest) -> Option<TypoResult> {
        catch_unwind(AssertUnwindSafe(|| {
            if !glint_core::romaji::correction_eligible(&r.raw) {
                return None;
            }
            let engine = self.corrector.as_ref()?;
            let mut request = glint_typo::TypoRequest::new(&r.raw).with_left_context(&r.context);
            if glint_core::romaji::is_kana_reading(&r.reading) {
                request = request.with_original_reading(&r.reading);
            }
            let result = engine.analyze(&request).ok()?;
            let decision = match result.decision {
                glint_typo::TypoDecision::KeepOriginal => return None,
                glint_typo::TypoDecision::PresentSuggestions => TypoDecision::PresentSuggestions,
                glint_typo::TypoDecision::PreferTopCandidate => TypoDecision::PreferTopCandidate,
            };
            let top = result.candidates.into_iter().next()?;
            if top.reading == r.reading || !glint_core::romaji::is_kana_reading(&top.reading) {
                return None;
            }
            Some(TypoResult {
                original_reading: r.reading.clone(),
                decision,
                model_id: result.model_id,
                suggestions: vec![TypoSuggestion {
                    reading: top.reading,
                    confidence: top.confidence,
                    reason: top.edit_kind,
                }],
            })
        }))
        .ok()
        .flatten()
    }
}

// Keep only the fields needed during composition. A full Mozc install has
// over a million rows; loading each verified shard separately bounds peak RAM.
// Offsets point into one UTF-8 buffer per verified shard. The input limit is
// 256 MiB per TSV. Keeping the original String allocations would also retain
// the allocator pages containing the discarded POS and provenance fields.
struct Word {
    start: u32,
    split: u32,
    end: u32,
    cost: i32,
}
struct Index {
    text: String,
    words: Vec<Word>,
}
impl Index {
    fn new(mut entries: Vec<glint_dict::Entry>) -> Self {
        entries.sort_unstable_by(|a, b| {
            (&a.reading, a.cost, &a.surface).cmp(&(&b.reading, b.cost, &b.surface))
        });
        entries
            .dedup_by(|a, b| a.reading == b.reading && a.cost == b.cost && a.surface == b.surface);
        let bytes = entries
            .iter()
            .map(|e| e.reading.len() + e.surface.len())
            .sum();
        let mut text = String::with_capacity(bytes);
        let mut words = Vec::with_capacity(entries.len());
        for e in &entries {
            let start = text.len() as u32;
            text.push_str(&e.reading);
            let split = text.len() as u32;
            text.push_str(&e.surface);
            words.push(Word {
                start,
                split,
                end: text.len() as u32,
                cost: e.cost,
            });
        }
        Self { text, words }
    }

    fn matches(&self, reading: &str) -> impl Iterator<Item = (i32, &str)> {
        let key = |w: &Word| &self.text[w.start as usize..w.split as usize];
        let start = self.words.partition_point(|w| key(w) < reading);
        let end = self.words.partition_point(|w| key(w) <= reading);
        self.words[start..end]
            .iter()
            .map(|w| (w.cost, &self.text[w.split as usize..w.end as usize]))
    }
}

struct Packs {
    shards: Arc<Vec<std::sync::OnceLock<Index>>>,
    cancel: Option<Arc<AtomicBool>>,
}
impl Drop for Packs {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
    }
}

struct LoadGeneration {
    id: u64,
    cancel: Arc<AtomicBool>,
}

struct LoaderRegistration {
    #[allow(dead_code)]
    generation: u64,
    #[allow(dead_code)]
    cancel: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

struct LoaderRegistry {
    next_generation: u64,
    current: Option<Arc<AtomicBool>>,
    handles: Vec<LoaderRegistration>,
}

// Explicit generation/cancellation replaces reference-count probing and a
// serialized execution slot bounds how many loaders can actually run at once.
// Reload/shutdown only wait when explicitly required by shutdown.
static LOADERS: Mutex<LoaderRegistry> = Mutex::new(LoaderRegistry {
    next_generation: 0,
    current: None,
    handles: Vec::new(),
});
static LOADER_SLOT: Mutex<()> = Mutex::new(());

fn new_load_generation() -> LoadGeneration {
    let mut registry = super::lock_unpoisoned(&LOADERS);
    if let Some(previous) = registry.current.take() {
        previous.store(true, Ordering::Release);
    }
    let mut live = Vec::with_capacity(registry.handles.len());
    for registration in registry.handles.drain(..) {
        if registration.handle.is_finished() {
            let _ = registration.handle.join();
        } else {
            live.push(registration);
        }
    }
    registry.handles = live;
    registry.next_generation = registry.next_generation.saturating_add(1);
    let cancel = Arc::new(AtomicBool::new(false));
    registry.current = Some(Arc::clone(&cancel));
    LoadGeneration {
        id: registry.next_generation,
        cancel,
    }
}

fn run_loader_caught<F>(cancel: &AtomicBool, load: F)
where
    F: FnOnce(&AtomicBool),
{
    let _slot = super::lock_unpoisoned(&LOADER_SLOT);
    if cancel.load(Ordering::Acquire) {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| load(cancel))).is_err() {
        eprintln!("glint: dictionary loader panicked");
    }
}

fn spawn_loader<F>(generation: LoadGeneration, load: F)
where
    F: FnOnce(&AtomicBool) + Send + 'static,
{
    let gen_id = generation.id;
    let cancel = Arc::clone(&generation.cancel);
    let worker_cancel = Arc::clone(&generation.cancel);
    let spawned = std::thread::Builder::new()
        .name("glint-dict-loader".to_string())
        .spawn(move || run_loader_caught(&worker_cancel, load));
    match spawned {
        Ok(handle) => {
            let mut registry = super::lock_unpoisoned(&LOADERS);
            if registry.next_generation != gen_id {
                cancel.store(true, Ordering::Release);
            }
            registry.handles.push(LoaderRegistration {
                generation: gen_id,
                cancel: generation.cancel,
                handle,
            });
        }
        Err(e) => eprintln!("glint: failed to spawn dictionary loader: {e}"),
    }
}

#[no_mangle]
pub extern "C" fn glint_dictionary_shutdown() {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let handles: Vec<_> = {
            let mut registry = super::lock_unpoisoned(&LOADERS);
            if let Some(current) = registry.current.take() {
                current.store(true, Ordering::Release);
            }
            registry
                .handles
                .drain(..)
                .map(|registration| {
                    registration.cancel.store(true, Ordering::Release);
                    registration.handle
                })
                .collect()
        };
        for worker in handles {
            let _ = worker.join();
        }
    }));
}

fn packs(background: bool) -> Arc<Packs> {
    packs_at(default_data_dir().join("dict"), background)
}

fn packs_at(root: PathBuf, background: bool) -> Arc<Packs> {
    type Cache = (PathBuf, Option<SystemTime>, Weak<Packs>);
    static CACHE: Mutex<Vec<Cache>> = Mutex::new(Vec::new());
    let stamp = root
        .join("state.json")
        .metadata()
        .and_then(|m| m.modified())
        .ok();
    let mut cache = super::lock_unpoisoned(&CACHE);
    if let Some((_, mtime, dict)) = cache
        .iter()
        .find(|(path, _, _)| path == &root)
    {
        if mtime == &stamp {
            if let Some(shared) = dict.upgrade() {
                return shared;
            }
        }
    }
    let state = glint_dict::store::load_state(&root).unwrap_or_else(|e| {
        eprintln!("glint: invalid dictionary state: {e}");
        glint_dict::State::empty()
    });
    let shards: Arc<Vec<std::sync::OnceLock<Index>>> = Arc::new(
        (0..state.enabled.len())
            .map(|_| Default::default())
            .collect(),
    );
    let dest = Arc::clone(&shards);
    let dir = root.join("packs");
    let load = move |cancel: &AtomicBool| {
        for ((id, version), slot) in state.enabled.into_iter().zip(dest.iter()) {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let path = dir.join(&id).join(&version);
            match glint_dict::verify_pack_dir(&path, Default::default()) {
                Ok(pack) if pack.manifest.pack_id == id && pack.manifest.version == version => {
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = slot.set(Index::new(pack.entries));
                }
                _ => eprintln!("glint: ignoring invalid pack {id}/{version}"),
            }
        }
    };
    // A session can observe a new state.json before Fcitx requests reload.
    let replacing = cache
        .iter()
        .find(|(path, _, _)| path == &root)
        .is_some_and(|(_, _, old)| old.upgrade().is_some());
    let generation = new_load_generation();
    let cancel = Arc::clone(&generation.cancel);
    let load_in_background = (background || replacing) && !shards.is_empty();
    let pack_cancel = if load_in_background {
        spawn_loader(generation, load);
        Some(cancel)
    } else {
        if !shards.is_empty() {
            run_loader_caught(&cancel, load);
        }
        None
    };
    let shared = Arc::new(Packs {
        shards,
        cancel: pack_cancel,
    });
    cache.retain(|(path, _, weak)| path == &root || weak.upgrade().is_some());
    cache.retain(|(path, _, _)| path != &root);
    cache.push((root, stamp, Arc::downgrade(&shared)));
    shared
}

// Fcitx keeps a reference even while all input contexts are closed.
pub struct GlintDictionary(#[allow(dead_code)] Arc<Packs>);
#[no_mangle]
pub extern "C" fn glint_dictionary_preload() -> *mut GlintDictionary {
    super::catch_ptr(|| Box::into_raw(Box::new(GlintDictionary(packs(true)))))
}
#[no_mangle]
pub unsafe extern "C" fn glint_dictionary_free(p: *mut GlintDictionary) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !p.is_null() {
            drop(unsafe { Box::from_raw(p) });
        }
    }));
}

struct Lookup {
    user: Index,
    packs: Arc<Packs>,
}
impl DictionaryLookup for Lookup {
    fn lookup(&mut self, reading: &str) -> Vec<DictionaryEntry> {
        let key = glint_dict::normalize_reading(reading);
        let mut words: Vec<_> = self
            .packs
            .shards
            .iter()
            .filter_map(|s| s.get())
            .flat_map(|s| s.matches(&key))
            .collect();
        words.sort_unstable();
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (source, (cost, surface)) in self
            .user
            .matches(&key)
            .map(|w| ("user", w))
            .chain(words.into_iter().map(|w| ("pack", w)))
        {
            if seen.insert(surface) {
                out.push(DictionaryEntry {
                    reading: reading.into(),
                    surface: surface.to_string(),
                    cost: cost.into(),
                    source: source.into(),
                });
            }
        }
        // Try a term followed by a particle without enumerating every substring.
        // Keep the rest verbatim, and leave full matches and model output first.
        if out.is_empty() && glint_core::romaji::is_kana_reading(&key) {
            if let Some(word) = self.term_with_tail(&key) {
                out.push(word);
            }
        }
        out
    }
}
impl Lookup {
    fn term_with_tail(&self, key: &str) -> Option<DictionaryEntry> {
        for (i, _) in key
            .char_indices()
            .skip(4)
            .take(16)
            .filter(|(_, c)| "はをがにでとのもへ".contains(*c))
            .take(2)
        {
            let (term, tail) = key.split_at(i);
            let best = self.user.matches(term).next().or_else(|| {
                self.packs
                    .shards
                    .iter()
                    .filter_map(|s| s.get()?.matches(term).next())
                    .min()
            });
            if let Some((cost, surface)) = best {
                if surface != term {
                    return Some(DictionaryEntry {
                        reading: key.into(),
                        surface: format!("{surface}{tail}"),
                        cost: cost.into(),
                        source: "pack".into(),
                    });
                }
            }
        }
        None
    }
}
pub(super) fn load_dictionary() -> Box<dyn DictionaryLookup> {
    let root = default_data_dir().join("dict");
    let (entries, error) = glint_dict::store::load_user(&root, Default::default());
    if let Some(e) = error {
        eprintln!("glint: invalid user dictionary: {e}")
    }
    Box::new(Lookup {
        user: Index::new(entries),
        packs: packs(false),
    })
}

struct Deferred;
impl TypoEngine for Deferred {
    fn suggest(&self, _: &str, reading: &str) -> TypoResult {
        TypoResult::keep(reading, "deferred")
    }
}
pub fn build_session(config: Config) -> Session {
    let history = History::load(
        Some(default_data_dir().join("history/history.jsonl")),
        config.history_enabled,
        config.history_max_entries,
    );
    let adapter = backend(&config);
    Session::new(
        config,
        adapter,
        Box::new(Deferred),
        load_dictionary(),
        history,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    static DICT_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn wait_loaded(packs: &Packs) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            if packs.shards.iter().all(|slot| slot.get().is_some()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn dropping_packs_does_not_wait_for_loader() {
        let _guard = super::super::lock_unpoisoned(&DICT_TEST_LOCK);
        let old = Packs {
            shards: Arc::default(),
            cancel: None,
        };
        let dest = old.shards.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_loader(new_load_generation(), move |_| {
            let _ = rx.recv_timeout(Duration::from_secs(2));
            drop(dest);
        });
        let started = Instant::now();
        drop(old);
        assert!(started.elapsed() < Duration::from_millis(100));
        tx.send(()).expect("loader must still be waiting");
        glint_dictionary_shutdown();
    }

    #[test]
    fn dictionary_loader_cancel_and_panic_are_contained() {
        let _guard = super::super::lock_unpoisoned(&DICT_TEST_LOCK);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let generation = new_load_generation();
        let old_cancel = Arc::clone(&generation.cancel);
        spawn_loader(generation, move |cancel| {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            done_tx.send(cancel.load(Ordering::Acquire)).unwrap();
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("loader should start");
        let _next_generation = new_load_generation();
        assert!(old_cancel.load(Ordering::Acquire), "old generation must be cancelled");
        release_tx.send(()).unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "old loader must observe cancellation"
        );

        // A panicking loader is caught; shutdown still joins cleanly and a
        // later generation can run normally.
        let panic_started = Arc::new(AtomicBool::new(false));
        let panic_worker = Arc::clone(&panic_started);
        spawn_loader(new_load_generation(), move |_| {
            panic_worker.store(true, Ordering::Release);
            panic!("simulated loader panic");
        });
        let start = Instant::now();
        while !panic_started.load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(2), "panic loader did not start");
            std::thread::yield_now();
        }
        glint_dictionary_shutdown();
        let ran = Arc::new(AtomicBool::new(false));
        let ran_worker = Arc::clone(&ran);
        spawn_loader(new_load_generation(), move |_| {
            ran_worker.store(true, Ordering::Release);
        });
        let start = Instant::now();
        while !ran.load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(2), "reload after panic did not run");
            std::thread::yield_now();
        }
        glint_dictionary_shutdown();
        assert!(ran.load(Ordering::Acquire));
    }

    #[test]
    fn dictionary_shutdown_and_reload_are_safe() {
        let _guard = super::super::lock_unpoisoned(&DICT_TEST_LOCK);
        let root = std::env::temp_dir().join(format!(
            "glint-ffi-dict-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/dict/common_valid.tsv");
        let manager = glint_dict::DictManager::open(&root);
        let options = glint_dict::ImportOptions::new(
            "sample",
            "1",
            "CC0-1.0 (synthetic test fixture)",
            "synthetic:fixture",
        );
        manager.import_tsv(&fixture, &options).unwrap();
        let mut manager = glint_dict::DictManager::open(&root);
        manager.enable("sample", "1").unwrap();

        let first = packs_at(root.clone(), true);
        assert!(wait_loaded(&first), "initial background load must finish");
        let cached = packs_at(root.clone(), false);
        assert!(Arc::ptr_eq(&first, &cached), "unchanged state reuses packs");

        std::thread::sleep(Duration::from_millis(20));
        let state_path = root.join("state.json");
        let mut bytes = std::fs::read(&state_path).unwrap();
        bytes.push(b'\n');
        std::fs::write(&state_path, bytes).unwrap();
        let reloaded = packs_at(root.clone(), true);
        assert!(!Arc::ptr_eq(&first, &reloaded), "changed state creates new packs");
        assert!(wait_loaded(&reloaded), "reloaded background load must finish");
        glint_dictionary_shutdown();
        drop((first, cached, reloaded));

        // Shutdown must not prevent a later reload from starting fresh work.
        let after_shutdown = packs_at(root.clone(), true);
        assert!(wait_loaded(&after_shutdown), "reload after shutdown must finish");
        glint_dictionary_shutdown();
        drop(after_shutdown);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn model_panic_inside_lock_is_caught_and_next_conversion_recovers() {
        let model = Model {
            engine: Mutex::new(GlintMitsume::new(ModelSpec::new(
                "/nonexistent/libmitsume_ggml.so",
                "/nonexistent/model",
            ))),
            waiting: Default::default(),
            wake: Default::default(),
        };
        let work = Work::new(Arc::default(), false, 5_000);
        let panicked = model.run(&work, |_| -> Result<(), ConversionError> {
            panic!("simulated inference panic");
        });
        assert!(matches!(panicked, Err(ConversionError::Failed(_))));
        assert!(!model.engine.is_poisoned());
        assert_eq!(model.run(&work, |_| Ok(7)).unwrap(), 7);
        assert!(!model.engine.is_poisoned());

        let panicked = model.with_engine(|_| -> Result<(), ConversionError> {
            panic!("simulated direct panic");
        });
        assert!(matches!(panicked, Err(ConversionError::Failed(_))));
        assert!(!model.engine.is_poisoned());
        assert_eq!(model.with_engine(|_| Ok(9)).unwrap(), 9);
    }

    #[test]
    fn waiting_inference_skips_stale_work_and_prefers_explicit_then_newest() {
        use std::sync::atomic::AtomicU64;
        let model = shared_model(&Config {
            model_id: "queue-test".into(),
            ..Config::default()
        });
        let lock = super::super::lock_unpoisoned(&model.engine);
        let order = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            let cancelled = Arc::new(AtomicU64::new(0));
            for i in 0..4 {
                let current = if i == 0 {
                    cancelled.clone()
                } else {
                    Arc::default()
                };
                let work = Work::new(current, i != 2, 3000);
                let (m, seen) = (&model, &order);
                scope.spawn(move || {
                    let result = m.run(&work, |_| {
                        super::super::lock_unpoisoned(seen).push(i);
                        Ok(())
                    });
                    assert_eq!(result.is_ok(), i != 0);
                });
            }
            let start = std::time::Instant::now();
            while super::super::lock_unpoisoned(&model.waiting).len() != 4 {
                assert!(start.elapsed().as_secs() < 2);
                std::thread::yield_now();
            }
            cancelled.store(0, std::sync::atomic::Ordering::Release);
            let expired = Work::new(Arc::default(), false, 1);
            assert!(model.run(&expired, |_| Ok(())).is_err());
            drop(lock);
        });
        assert_eq!(order.into_inner().unwrap(), [2, 3, 1]);
    }

    #[test]
    fn term_before_particle_keeps_following_text() {
        let lookup = Lookup {
            user: Index {
                text: "すいろん推論".into(),
                words: vec![Word {
                    start: 0,
                    split: 12,
                    end: 18,
                    cost: 1,
                }],
            },
            packs: Arc::new(Packs {
                shards: Arc::default(),
                cancel: None,
            }),
        };
        assert_eq!(
            lookup.term_with_tail("すいろんをためす").unwrap().surface,
            "推論をためす"
        );
    }

    #[test]
    fn same_model_is_shared_only_for_matching_runtime_options() {
        let mut config = Config::default();
        let a = shared_model(&config);
        let b = shared_model(&config);
        assert!(Arc::ptr_eq(&a, &b));
        config.model_threads += 1;
        assert!(!Arc::ptr_eq(&a, &shared_model(&config)));
    }

    #[test]
    fn glow_decays_smoothly() {
        assert!(super::super::glint_glow_alpha(0, 150, 0.2) > 0.19);
        assert!((super::super::glint_glow_alpha(75, 150, 0.2) - 0.05).abs() < 0.001);
        assert_eq!(super::super::glint_glow_alpha(150, 150, 0.2), 0.0);
    }
}

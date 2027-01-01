//! Process-wide read-only assets. Input, context and generations stay per session.
use glint_core::{
    config::{default_data_dir, Config},
    conversion::ConversionAdapter,
    dictionary::{DictionaryEntry, DictionaryLookup},
    history::History,
    session::Session,
    types::{Candidate, ConversionError, ConversionRequest},
    typo::{TypoDecision, TypoEngine, TypoResult, TypoSuggestion},
};

use glint_mitsume::{GlintMitsume, ModelSpec};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::SystemTime,
};

type Model = Mutex<GlintMitsume>;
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
    let mut models = MODELS.lock().unwrap();
    models.retain(|(_, m)| m.strong_count() > 0);
    let model = models
        .iter()
        .find(|(s, _)| s == &spec)
        .and_then(|(_, m)| m.upgrade())
        .unwrap_or_else(|| {
            let m = Arc::new(Mutex::new(GlintMitsume::new(spec.clone())));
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
    let mut cache = CACHE.lock().unwrap();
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
        self.model.lock().unwrap().convert(r)
    }
    fn convert_live(&mut self, r: &ConversionRequest) -> Result<Vec<Candidate>, ConversionError> {
        self.model.lock().unwrap().convert_live(r)
    }
    fn correct(&self, r: &ConversionRequest) -> Option<TypoResult> {
        if !(3..=32).contains(&r.raw.len()) || !r.raw.bytes().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        let engine = self.corrector.as_ref()?;
        let request = glint_typo::TypoRequest::new(&r.raw)
            .with_original_reading(&r.reading)
            .with_left_context(&r.context);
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
    loader: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Packs {
    fn drop(&mut self) {
        // No code may keep running after the Fcitx addon is unloaded.
        if let Some(worker) = self.loader.take() {
            let _ = worker.join();
        }
    }
}
fn packs(background: bool) -> Arc<Packs> {
    type Cache = (PathBuf, Option<SystemTime>, Weak<Packs>);
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let root = default_data_dir().join("dict");
    let stamp = root
        .join("state.json")
        .metadata()
        .and_then(|m| m.modified())
        .ok();
    let mut cache = CACHE.lock().unwrap();
    if let Some((path, mtime, dict)) = &*cache {
        if path == &root && mtime == &stamp {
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
    let dest = shards.clone();
    let dir = root.join("packs");
    let load = move || {
        for ((id, version), slot) in state.enabled.into_iter().zip(dest.iter()) {
            if Arc::strong_count(&dest) == 1 {
                break;
            }
            let path = dir.join(&id).join(&version);
            match glint_dict::verify_pack_dir(&path, Default::default()) {
                Ok(pack) if pack.manifest.pack_id == id && pack.manifest.version == version => {
                    let _ = slot.set(Index::new(pack.entries));
                }
                _ => eprintln!("glint: ignoring invalid pack {id}/{version}"),
            }
        }
    };
    let loader = if background && !shards.is_empty() {
        Some(std::thread::spawn(load))
    } else {
        load();
        None
    };
    let shared = Arc::new(Packs { shards, loader });
    *cache = Some((root, stamp, Arc::downgrade(&shared)));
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
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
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
        out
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

//! IME state machine and conversion assembly.
//!
//! The engine is synchronous and headless. A `Session` pairs it with a
//! `ConversionRuntime` worker so key events never block on inference.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::Config;
use crate::conversion::ConversionAdapter;
use crate::dictionary::{DictionaryEntry, DictionaryLookup};
use crate::history::History;
use crate::romaji::Composer;
use crate::runtime::{ConversionJob, ConversionResult};
use crate::scheduler::Scheduler;
use crate::types::{
    Candidate, ConversionRequest, InputClass, KeyInput, Mode, RejectReason, EVENT_CANDIDATES,
    EVENT_COMMIT, EVENT_FALLBACK, EVENT_STALE_DISCARDED,
};
use crate::typo::{TypoDecision, TypoEngine, TypoResult};

static JOB_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub struct EngineKeyResult {
    pub handled: bool,
    pub job: Option<ConversionJob>,
    pub events: u32,
}

struct PendingMeta {
    raw: String,
    original_reading: String,
    typo: TypoResult,
    dict_original: Vec<DictionaryEntry>,
    dict_corrected: Vec<DictionaryEntry>,
    corrected_requested: bool,
}

pub struct Engine {
    config: Config,
    mode: Mode,
    protected: bool,
    restored_original: bool,
    composer: Composer,
    converting: bool,
    candidates: Vec<Candidate>,
    selected: usize,
    scheduler: Scheduler,
    pending: HashMap<u64, PendingMeta>,
    pending_commit: Option<String>,
    left_context: String,
    typo: Box<dyn TypoEngine + Send>,
    dictionary: Box<dyn DictionaryLookup + Send>,
    history: History,
    last_fallback_reason: Option<String>,
}

impl Engine {
    pub fn new(
        config: Config,
        typo: Box<dyn TypoEngine + Send>,
        dictionary: Box<dyn DictionaryLookup + Send>,
        history: History,
    ) -> Self {
        let deadline = config.deadline_ms;
        Self {
            scheduler: Scheduler::new(16, deadline),
            config,
            mode: Mode::Composing,
            protected: false,
            restored_original: false,
            composer: Composer::new(),
            converting: false,
            candidates: Vec::new(),
            selected: 0,
            pending: HashMap::new(),
            pending_commit: None,
            left_context: String::new(),
            typo,
            dictionary,
            history,
            last_fallback_reason: None,
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    pub fn history_mut(&mut self) -> &mut History {
        &mut self.history
    }

    pub fn last_fallback_reason(&self) -> Option<&str> {
        self.last_fallback_reason.as_deref()
    }

    pub(crate) fn replace_dictionary(&mut self, dictionary: Box<dyn DictionaryLookup + Send>) {
        self.dictionary = dictionary;
    }

    pub fn update_config(&mut self, config: Config) {
        self.scheduler.set_deadline_ms(config.deadline_ms);
        self.history.set_enabled(config.history_enabled);
        self.history
            .set_max_entries(config.history_max_entries);
        self.typo
            .configure(config.typo_auto, config.typo_show);
        self.config = config;
    }

    pub fn set_context(&mut self, context: &str) {
        let max = self.config.context_chars;
        let mut chars: Vec<char> = context.chars().collect();
        if chars.len() > max {
            chars = chars[chars.len() - max..].to_vec();
        }
        let next: String = chars.into_iter().collect();
        if next == self.left_context {
            return;
        }
        self.left_context = next;
        if self.converting || !self.pending.is_empty() {
            // A pending result belongs to the previous context (for example
            // after a focus or surrounding-text switch). Invalidate it while
            // preserving the uncommitted preedit.
            self.invalidate_pending();
            self.candidates.clear();
            self.converting = false;
            self.selected = 0;
            self.restored_original = false;
            if self.mode == Mode::Converting {
                self.mode = Mode::Composing;
            }
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn classification(&self) -> InputClass {
        if self.protected {
            return InputClass::Protected;
        }
        match self.mode {
            Mode::Off => InputClass::Off,
            Mode::Direct => InputClass::Direct,
            Mode::Composing => InputClass::Composing,
            Mode::Converting => InputClass::Converting,
        }
    }

    pub fn set_mode(&mut self, mode: Mode) {
        if self.protected && mode != Mode::Off {
            return;
        }
        let target = match mode {
            Mode::Converting => Mode::Composing,
            other => other,
        };
        if target == self.mode {
            return;
        }
        if matches!(target, Mode::Off | Mode::Direct) {
            // Direct/Off input must not retain hidden composition state or
            // accept results from a conversion started in another mode.
            self.invalidate_pending();
            self.composer.clear();
            self.candidates.clear();
            self.converting = false;
            self.restored_original = false;
            self.selected = 0;
            self.pending_commit = None;
        }
        self.mode = target;
    }

    pub fn set_protected(&mut self, protected: bool) {
        if protected == self.protected {
            return;
        }
        self.protected = protected;
        if protected {
            // Protected input must pass through untouched and never keep
            // composition state or history.
            self.invalidate_pending();
            self.composer.clear();
            self.candidates.clear();
            self.converting = false;
            self.restored_original = false;
            self.selected = 0;
            self.mode = Mode::Off;
        } else {
            self.mode = Mode::Composing;
        }
    }

    pub fn is_protected(&self) -> bool {
        self.protected
    }

    pub fn generation(&self) -> u64 {
        self.scheduler.generation()
    }

    pub fn raw(&self) -> &str {
        self.composer.raw()
    }

    pub fn reading(&self) -> &str {
        self.composer.reading()
    }

    pub fn preedit(&self) -> String {
        if self.protected || matches!(self.mode, Mode::Off | Mode::Direct) {
            return String::new();
        }
        if self.composer.is_empty() {
            return String::new();
        }
        if self.restored_original {
            self.composer.raw().to_string()
        } else {
            self.composer.preedit().to_string()
        }
    }

    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn is_converting(&self) -> bool {
        self.converting
    }

    pub fn select(&mut self, index: usize) -> bool {
        if index < self.candidates.len() {
            self.mode = Mode::Converting;
            self.selected = index;
            true
        } else {
            false
        }
    }

    pub fn take_commit(&mut self) -> Option<String> {
        self.pending_commit.take()
    }

    pub fn has_pending_commit(&self) -> bool {
        self.pending_commit.is_some()
    }

    fn invalidate_pending(&mut self) {
        self.scheduler.invalidate();
        self.pending.clear();
    }

    fn reset_composition(&mut self) {
        self.invalidate_pending();
        self.composer.clear();
        self.candidates.clear();
        self.selected = 0;
        self.converting = false;
        self.restored_original = false;
        self.pending_commit = None;
        self.mode = Mode::Composing;
    }

    pub fn key(&mut self, key: KeyInput, modifiers: u32, now_ms: u64) -> EngineKeyResult {
        let mut events = 0u32;
        self.pending_commit = None;

        // Switch key toggling. Protected input is left entirely to the client.
        if self.config.matches_switch_key(&key, modifiers) {
            if self.protected {
                return EngineKeyResult {
                    handled: false,
                    job: None,
                    events,
                };
            }
            if matches!(self.mode, Mode::Off | Mode::Direct) {
                self.mode = Mode::Composing;
            } else if self.mode == Mode::Composing
                && !self.converting
                && self.composer.is_empty()
                && self.candidates.is_empty()
            {
                self.mode = Mode::Direct;
            }
            // When a preedit is present the switch is absorbed without losing
            // the pending composition (accepted by requirement P0-R02).
            return EngineKeyResult {
                handled: true,
                job: None,
                events,
            };
        }

        if self.protected {
            return EngineKeyResult {
                handled: false,
                job: None,
                events,
            };
        }
        if matches!(self.mode, Mode::Off | Mode::Direct) {
            return EngineKeyResult {
                handled: false,
                job: None,
                events,
            };
        }

        // A live job uses the conversion scheduler but leaves the reading unselected.
        if self.converting && self.mode == Mode::Composing
            && (matches!(key, KeyInput::Space)
                || (!self.candidates.is_empty() && matches!(key, KeyInput::Down | KeyInput::Tab | KeyInput::Up)))
        {
            if self.candidates.is_empty() {
                self.invalidate_pending();
                let (job, events) = self.trigger_conversion(now_ms);
                return EngineKeyResult { handled: true, job, events };
            }
            self.mode = Mode::Converting;
            if matches!(key, KeyInput::Up) {
                self.selected = self.candidates.len() - 1;
            }
            return EngineKeyResult { handled: true, job: None, events: EVENT_CANDIDATES };
        }

        match key {
            KeyInput::Escape => {
                if self.cancel(now_ms) {
                    events |= EVENT_CANDIDATES;
                }
                return EngineKeyResult {
                    handled: true,
                    job: None,
                    events,
                };
            }
            KeyInput::Backspace => {
                if self.composer.is_empty() && !self.converting {
                    return EngineKeyResult {
                        handled: false,
                        job: None,
                        events,
                    };
                }
                if self.converting {
                    self.invalidate_pending();
                    self.converting = false;
                    self.mode = Mode::Composing;
                    self.candidates.clear();
                    self.selected = 0;
                    events |= EVENT_CANDIDATES;
                }
                if self.restored_original {
                    self.composer.pop_raw();
                } else {
                    self.composer.pop_char();
                }
                self.restored_original = false;
                if self.composer.is_empty() {
                    self.candidates.clear();
                }
                return EngineKeyResult {
                    handled: true,
                    job: None,
                    events,
                };
            }
            KeyInput::Char(c) => {
                if self.converting {
                    self.invalidate_pending();
                    self.converting = false;
                    self.mode = Mode::Composing;
                    self.candidates.clear();
                    self.selected = 0;
                    events |= EVENT_CANDIDATES;
                }
                self.restored_original = false;
                if !self.composer.push_char(c) {
                    return EngineKeyResult {
                        handled: false,
                        job: None,
                        events,
                    };
                }
                return EngineKeyResult {
                    handled: true,
                    job: None,
                    events,
                };
            }
            KeyInput::Space => {
                if self.converting && !self.candidates.is_empty() {
                    self.selected = (self.selected + 1) % self.candidates.len();
                    events |= EVENT_CANDIDATES;
                    return EngineKeyResult {
                        handled: true,
                        job: None,
                        events,
                    };
                }
                if self.converting {
                    return EngineKeyResult {
                        handled: true,
                        job: None,
                        events,
                    };
                }
                if self.composer.is_empty() {
                    return EngineKeyResult {
                        handled: false,
                        job: None,
                        events,
                    };
                }
                let (job, trigger_events) = self.trigger_conversion(now_ms);
                return EngineKeyResult {
                    handled: true,
                    job,
                    events: trigger_events,
                };
            }
            KeyInput::Enter => {
                if self.mode == Mode::Converting && !self.candidates.is_empty() {
                    if self.commit_selected().is_some() {
                        events |= EVENT_COMMIT | EVENT_CANDIDATES;
                    }
                    return EngineKeyResult {
                        handled: true,
                        job: None,
                        events,
                    };
                }
                if !self.composer.is_empty() {
                    if self.commit_current().is_some() {
                        events |= EVENT_COMMIT | EVENT_CANDIDATES;
                    }
                    return EngineKeyResult {
                        handled: true,
                        job: None,
                        events,
                    };
                }
                return EngineKeyResult {
                    handled: false,
                    job: None,
                    events,
                };
            }
            KeyInput::Up => {
                if !self.candidates.is_empty() {
                    let len = self.candidates.len();
                    self.selected = if self.selected == 0 { len - 1 } else { self.selected - 1 };
                    events |= EVENT_CANDIDATES;
                    return EngineKeyResult {
                        handled: true,
                        job: None,
                        events,
                    };
                }
                return EngineKeyResult {
                    handled: false,
                    job: None,
                    events,
                };
            }
            KeyInput::Down | KeyInput::Tab => {
                if !self.candidates.is_empty() {
                    self.selected = (self.selected + 1) % self.candidates.len();
                    events |= EVENT_CANDIDATES;
                    return EngineKeyResult {
                        handled: true,
                        job: None,
                        events,
                    };
                }
                return EngineKeyResult {
                    handled: false,
                    job: None,
                    events,
                };
            }
            KeyInput::Left | KeyInput::Right => EngineKeyResult {
                handled: false,
                job: None,
                events,
            },
        }
    }

    pub(crate) fn preview(&mut self, now_ms: u64) -> Option<ConversionJob> {
        if self.config.preview_count == 0 || self.classification() != InputClass::Composing || self.converting
            || self.restored_original || (!self.composer.is_kana() && !crate::romaji::correction_eligible(self.composer.raw()))
            || !self.composer.pending_suffix().is_empty()
        {
            return None;
        }
        let (job, _) = self.trigger_conversion(now_ms);
        if job.is_some() {
            self.mode = Mode::Composing;
        }
        job
    }

    fn trigger_conversion(&mut self, now_ms: u64) -> (Option<ConversionJob>, u32) {
        let raw = self.composer.raw().to_string();
        if raw.is_empty() {
            return (None, 0);
        }
        let original_reading = if self.composer.is_kana() {
            self.composer.reading().to_string()
        } else {
            self.composer.effective_reading().to_string()
        };
        let context = self.left_context.clone();
        self.restored_original = false;
        self.candidates.clear();
        self.selected = 0;
        self.last_fallback_reason = None;

        // Non-kana input (ASCII/URL/code/literal) never goes to the neural
        // converter; keep the original text as the fallback candidate.
        if !crate::romaji::is_kana_reading(&original_reading) && !crate::romaji::correction_eligible(&raw) {
            let _ = self.scheduler.invalidate();
            self.converting = true;
            self.mode = Mode::Converting;
            self.candidates = self.fallback_candidates(&raw, &original_reading, &[], None);
            self.selected = 0;
            self.last_fallback_reason = Some("non-kana input preserved".to_string());
            return (None, EVENT_CANDIDATES | EVENT_FALLBACK);
        }

        let typo = self.typo.suggest(&raw, &original_reading);
        let correction = if typo.decision != TypoDecision::KeepOriginal {
            typo.suggestions
                .iter()
                .find(|s| !s.reading.is_empty() && s.reading != original_reading)
                .map(|s| s.reading.clone())
        } else {
            None
        };
        let corrected_requested = correction.is_some();

        let meta = self.scheduler.begin(now_ms);
        let generation = meta.generation;
        let deadline_ms = meta.deadline_ms;
        let limit = self.config.max_candidates;
        let mut requests = Vec::with_capacity(2);
        requests.push(ConversionRequest {
            reading: original_reading.clone(),
            raw: raw.clone(),
            context: context.clone(),
            limit,
            deadline_ms,
            generation,
        });
        if let Some(corrected_reading) = &correction {
            requests.push(ConversionRequest {
                reading: corrected_reading.clone(),
                raw: raw.clone(),
                context,
                limit,
                deadline_ms,
                generation,
            });
        }
        let dict_original = self
            .dictionary
            .lookup(&original_reading)
            .into_iter()
            .collect::<Vec<_>>();
        let dict_corrected = correction
            .as_deref()
            .map(|r| self.dictionary.lookup(r))
            .unwrap_or_default();
        self.pending.insert(
            generation,
            PendingMeta {
                raw: raw.clone(),
                original_reading,
                typo,
                dict_original,
                dict_corrected,
                corrected_requested,
            },
        );
        self.converting = true;
        self.mode = Mode::Converting;
        let job = ConversionJob {
            generation,
            requests,
            budget_ms: deadline_ms.saturating_sub(now_ms),
        };
        (Some(job), 0)
    }

    pub fn apply_result(&mut self, result: ConversionResult, now_ms: u64) -> u32 {
        let generation = result.generation;
        let meta = self.pending.remove(&generation);
        match self.scheduler.accept(generation, now_ms) {
            Err(RejectReason::Stale) | Err(RejectReason::Unknown) => {
                EVENT_STALE_DISCARDED
            }
            Err(RejectReason::Expired) => {
                self.scheduler.finish(generation);
                if generation != self.scheduler.generation() || !self.converting {
                    return EVENT_STALE_DISCARDED;
                }
                let (raw, reading, dict) = if let Some(meta) = meta {
                    (meta.raw, meta.original_reading, meta.dict_original)
                } else {
                    (
                        self.composer.raw().to_string(),
                        self.composer.effective_reading().to_string(),
                        Vec::new(),
                    )
                };
                self.candidates = self.fallback_candidates(&raw, &reading, &dict, None);
                self.selected = 0;
                self.last_fallback_reason = Some("conversion deadline exceeded".to_string());
                EVENT_CANDIDATES | EVENT_FALLBACK | EVENT_STALE_DISCARDED
            }
            Ok(_) => {
                let Some(mut meta) = meta else {
                    self.scheduler.finish(generation);
                    return EVENT_STALE_DISCARDED;
                };
                if generation != self.scheduler.generation() || !self.converting {
                    self.scheduler.finish(generation);
                    return EVENT_STALE_DISCARDED;
                }
                if let Some(typo) = &result.correction {
                    if let Some(top) = typo.suggestions.first() {
                        meta.typo = typo.clone();
                        meta.corrected_requested = true;
                        meta.dict_corrected = self.dictionary.lookup(&top.reading);
                    }
                }
                let (candidates, fallback_used, reason) =
                    self.assemble_candidates(&meta, &result);
                self.candidates = candidates;
                self.selected = 0;
                self.scheduler.finish(generation);
                if fallback_used {
                    self.last_fallback_reason = Some(reason);
                    EVENT_CANDIDATES | EVENT_FALLBACK
                } else {
                    EVENT_CANDIDATES
                }
            }
        }
    }

    fn assemble_candidates(
        &self,
        meta: &PendingMeta,
        result: &ConversionResult,
    ) -> (Vec<Candidate>, bool, String) {
        let orig_outcome = result.outcomes.first();
        let corr_outcome = result.outcomes.get(1);
        let mut orig_ok: Vec<Candidate> = Vec::new();
        let mut failure_reason = String::new();
        let mut orig_failed = true;
        if let Some(outcome) = orig_outcome {
            match &outcome.result {
                Ok(list) => {
                    orig_failed = false;
                    for mut cand in list.clone() {
                        cand.source = "mitsume".to_string();
                        orig_ok.push(cand);
                    }
                }
                Err(err) => {
                    failure_reason = err.to_string();
                }
            }
        } else {
            failure_reason = "no conversion request".to_string();
        }
        let mut corr_ok: Vec<Candidate> = Vec::new();
        if meta.corrected_requested {
            if let Some(outcome) = corr_outcome {
                if let Ok(list) = &outcome.result {
                    for mut cand in list.clone() {
                        cand.source = "mitsume-corrected".to_string();
                        corr_ok.push(cand);
                    }
                }
            }
        }
        let typo_conf = meta
            .typo
            .suggestions
            .first()
            .map(|s| s.confidence);
        let mut corrected_list: Vec<Candidate> = Vec::new();
        for mut cand in corr_ok {
            cand.typo_confidence = typo_conf;
            push_unique(&mut corrected_list, cand);
        }
        for entry in &meta.dict_corrected {
            push_unique(
                &mut corrected_list,
                Candidate {
                    surface: entry.surface.clone(),
                    reading: entry.reading.clone(),
                    score: -(entry.cost as f64),
                    source: "dictionary-typo".to_string(),
                    typo_confidence: typo_conf,
                },
            );
        }
        if corrected_list.is_empty() && meta.typo.decision != TypoDecision::KeepOriginal {
            if let Some(suggestion) = meta.typo.suggestions.first() {
                push_unique(
                    &mut corrected_list,
                    Candidate {
                        surface: suggestion.reading.clone(),
                        reading: suggestion.reading.clone(),
                        score: suggestion.confidence,
                        source: "typo".to_string(),
                        typo_confidence: Some(suggestion.confidence),
                    },
                );
            }
        }
        let orig_dict: Vec<Candidate> = meta
            .dict_original
            .iter()
            .map(|entry| Candidate {
                surface: entry.surface.clone(),
                reading: entry.reading.clone(),
                score: -(entry.cost as f64),
                source: "dictionary".to_string(),
                typo_confidence: None,
            })
            .collect();

        let mut ordered: Vec<Candidate> = Vec::new();
        // Explicit user mappings take precedence even when Mitsume fills the list.
        for (entry, candidate) in meta.dict_original.iter().zip(&orig_dict) {
            if entry.source == "user" {
                push_unique(&mut ordered, candidate.clone());
            }
        }
        let user_count = ordered.len();
        // Reserve one slot for the best pack surface absent from the model.
        if let Some((_, best)) = meta.dict_original.iter().zip(&orig_dict).find(|(entry, word)| {
            entry.source == "pack" && !orig_ok.iter().any(|c| c.surface == word.surface)
                && !ordered.iter().any(|c| c.surface == word.surface)
        }) {
            orig_ok.insert(orig_ok.len().min(1), best.clone());
        }
        match meta.typo.decision {
            TypoDecision::KeepOriginal => {
                for c in orig_ok {
                    push_unique(&mut ordered, c);
                }
                for c in orig_dict {
                    push_unique(&mut ordered, c);
                }
            }
            TypoDecision::PresentSuggestions => {
                if !crate::romaji::is_kana_reading(&meta.original_reading) {
                    append_fallback(&mut ordered, &meta.raw, &meta.original_reading);
                }
                if orig_ok.is_empty() {
                    for c in &corrected_list {
                        push_unique(&mut ordered, c.clone());
                    }
                    for c in orig_dict {
                        push_unique(&mut ordered, c);
                    }
                } else {
                    let mut iter = orig_ok.into_iter();
                    if let Some(first) = iter.next() {
                        push_unique(&mut ordered, first);
                    }
                    for c in &corrected_list {
                        push_unique(&mut ordered, c.clone());
                    }
                    for c in iter {
                        push_unique(&mut ordered, c);
                    }
                    for c in orig_dict {
                        push_unique(&mut ordered, c);
                    }
                }
            }
            TypoDecision::PreferTopCandidate => {
                for c in &corrected_list {
                    push_unique(&mut ordered, c.clone());
                }
                for c in orig_ok {
                    push_unique(&mut ordered, c);
                }
                for c in orig_dict {
                    push_unique(&mut ordered, c);
                }
            }
        }
        append_fallback(&mut ordered, &meta.raw, &meta.original_reading);
        self.rank_history(&mut ordered[user_count..], &meta.original_reading);
        // A high-confidence correction can fill the entire list. Keep a way
        // to select the literal input even when the model returns many rows.
        if !crate::romaji::is_kana_reading(&meta.original_reading) && self.config.max_candidates > 1 {
            if let Some(i) = ordered.iter().position(|c| c.surface == meta.raw) {
                if i >= self.config.max_candidates {
                    ordered.swap(i, self.config.max_candidates - 1);
                }
            }
        }
        ordered.truncate(self.config.max_candidates);
        if ordered.is_empty() {
            append_fallback(&mut ordered, &meta.raw, &meta.original_reading);
            ordered.truncate(self.config.max_candidates);
        }
        let fallback_used = orig_failed;
        let reason = if fallback_used {
            if failure_reason.is_empty() {
                "conversion unavailable; kana/raw fallback".to_string()
            } else {
                failure_reason
            }
        } else {
            String::new()
        };
        (ordered, fallback_used, reason)
    }

    fn history_key(candidate: &Candidate, original: &str) -> String {
        if candidate.typo_confidence.is_some() {
            format!("typo:{}", candidate.reading)
        } else {
            original.to_owned()
        }
    }

    fn rank_history(&self, candidates: &mut [Candidate], reading: &str) {
        if self.protected || !self.history.is_enabled() { return; }
        let now = History::now_secs();
        candidates.sort_by_cached_key(|c| {
            let key = Self::history_key(c, reading);
            std::cmp::Reverse(self.history.score(&key, &c.surface, now, false).to_bits())
        });
    }

    fn fallback_candidates(
        &self,
        raw: &str,
        original_reading: &str,
        dict: &[DictionaryEntry],
        typo_conf: Option<f64>,
    ) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        for entry in dict {
            push_unique(
                &mut out,
                Candidate {
                    surface: entry.surface.clone(),
                    reading: entry.reading.clone(),
                    score: -(entry.cost as f64),
                    source: "dictionary".to_string(),
                    typo_confidence: typo_conf,
                },
            );
        }
        append_fallback(&mut out, raw, original_reading);
        let users = dict.iter().take_while(|e| e.source == "user").count().min(out.len());
        self.rank_history(&mut out[users..], original_reading);
        out.truncate(self.config.max_candidates);
        out
    }

    /// Check the active job deadline. When expired, switch to kana/raw
    /// fallback immediately and discard any late backend result.
    pub fn tick(&mut self, now_ms: u64) -> u32 {
        let mut events = 0u32;
        if self.converting {
            if let Some(job) = self.scheduler.active_deadline() {
                if job.generation == self.scheduler.generation() && now_ms > job.deadline_ms {
                    let meta = self.pending.remove(&job.generation);
                    self.scheduler.finish(job.generation);
                    let (raw, reading, dict) = if let Some(meta) = meta {
                        (meta.raw, meta.original_reading, meta.dict_original)
                    } else {
                        (
                            self.composer.raw().to_string(),
                            self.composer.effective_reading().to_string(),
                            Vec::new(),
                        )
                    };
                    self.candidates = self.fallback_candidates(&raw, &reading, &dict, None);
                    self.selected = 0;
                    self.last_fallback_reason =
                        Some("conversion deadline exceeded".to_string());
                    events |= EVENT_CANDIDATES | EVENT_FALLBACK | EVENT_STALE_DISCARDED;
                }
            }
        }
        self.scheduler.prune_expired(now_ms);
        events
    }

    pub fn select_next(&mut self) -> bool {
        if self.candidates.is_empty() {
            return false;
        }
        self.selected = (self.selected + 1) % self.candidates.len();
        true
    }

    pub fn select_prev(&mut self) -> bool {
        if self.candidates.is_empty() {
            return false;
        }
        let len = self.candidates.len();
        self.selected = if self.selected == 0 { len - 1 } else { self.selected - 1 };
        true
    }

    pub fn commit_selected(&mut self) -> Option<String> {
        self.finish_selection(true)
    }

    fn finish_selection(&mut self, explicit: bool) -> Option<String> {
        if self.mode != Mode::Converting || self.candidates.is_empty() {
            return None;
        }
        let index = self.selected.min(self.candidates.len() - 1);
        let candidate = self.candidates[index].clone();
        let corrected = candidate.typo_confidence.is_some();
        let reading = if corrected { &candidate.reading } else { self.reading() };
        let key = Self::history_key(&candidate, reading);
        let surface = candidate.surface;
        if explicit && crate::romaji::is_kana_reading(reading) && candidate.source != "fallback-literal" {
            self.history.record_selection(&key, &surface, glint_history::now_unix_ms(),
                self.protected, corrected);
        }
        self.reset_composition();
        self.pending_commit = Some(surface.clone());
        Some(surface)
    }

    pub fn commit_current(&mut self) -> Option<String> {
        if self.mode == Mode::Converting && !self.candidates.is_empty() {
            return self.finish_selection(false);
        }
        if self.composer.is_empty() {
            return None;
        }
        let surface = if self.restored_original {
            self.composer.raw().to_string()
        } else {
            self.composer.preedit().to_string()
        };
        if surface.is_empty() {
            return None;
        }
        self.reset_composition();
        self.pending_commit = Some(surface.clone());
        Some(surface)
    }

    /// Reset on focus movement or input-method switching. Uncommitted input
    /// is committed for normal input and discarded under protected input.
    /// Any in-flight conversion is invalidated before returning.
    pub fn reset(&mut self) -> Option<String> {
        if self.protected || matches!(self.mode, Mode::Off | Mode::Direct) {
            self.invalidate_pending();
            self.composer.clear();
            self.candidates.clear();
            self.converting = false;
            self.restored_original = false;
            self.selected = 0;
            self.pending_commit = None;
            return None;
        }
        if self.mode == Mode::Converting && !self.candidates.is_empty() {
            return self.finish_selection(false);
        }
        if !self.composer.is_empty() {
            return self.commit_current();
        }
        self.invalidate_pending();
        self.candidates.clear();
        self.converting = false;
        self.restored_original = false;
        self.selected = 0;
        self.mode = Mode::Composing;
        self.pending_commit = None;
        None
    }

    pub fn cancel(&mut self, _now_ms: u64) -> bool {
        if self.protected || matches!(self.mode, Mode::Off | Mode::Direct) {
            return false;
        }
        if self.composer.is_empty() {
            if self.converting || !self.candidates.is_empty() {
                self.invalidate_pending();
                self.candidates.clear();
                self.converting = false;
                self.mode = Mode::Composing;
                self.selected = 0;
                return true;
            }
            return false;
        }
        // Cancel conversion and restore the original typed keys in preedit.
        self.invalidate_pending();
        self.candidates.clear();
        self.converting = false;
        self.mode = Mode::Composing;
        self.selected = 0;
        if self.restored_original {
            // Second Escape clears the composition entirely.
            self.composer.clear();
            self.restored_original = false;
        } else {
            self.restored_original = true;
        }
        true
    }
}

fn push_unique(out: &mut Vec<Candidate>, candidate: Candidate) {
    if candidate.surface.is_empty() {
        return;
    }
    if out.iter().any(|c| c.surface == candidate.surface) {
        return;
    }
    out.push(candidate);
}

fn append_fallback(out: &mut Vec<Candidate>, raw: &str, original_reading: &str) {
    if raw.is_empty() && original_reading.is_empty() {
        return;
    }
    if crate::romaji::is_kana_reading(original_reading) {
        push_unique(
            out,
            Candidate {
                surface: original_reading.to_string(),
                reading: original_reading.to_string(),
                score: 0.0,
                source: "fallback-kana".to_string(),
                typo_confidence: None,
            },
        );
    }
    if let Some(reading) = crate::romaji::alternate_n_reading(raw, original_reading) {
        if !out.iter().any(|candidate| candidate.surface == reading) {
            out.insert(out.len().min(2), Candidate {
                surface: reading.clone(),
                reading,
                score: 0.0,
                source: "alternate-kana".to_string(),
                typo_confidence: None,
            });
        }
    }
    if !raw.is_empty() {
        push_unique(
            out,
            Candidate {
                surface: raw.to_string(),
                reading: if crate::romaji::is_kana_reading(original_reading) {
                    original_reading.to_string()
                } else {
                    raw.to_string()
                },
                score: 0.0,
                source: "fallback-literal".to_string(),
                typo_confidence: None,
            },
        );
    }
}

/// Helper used by tests to keep job ids unique across sessions if needed.
pub fn next_job_id() -> u64 {
    JOB_COUNTER.fetch_add(1, Ordering::Relaxed)
}

// Keep the adapter import referenced for API documentation tests.
#[allow(dead_code)]
fn _adapter_type_touch(_: &dyn ConversionAdapter) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ConversionError;
    use crate::runtime::ConversionResult;
    use crate::runtime::AdapterOutcome;
    use crate::types::MOD_SHIFT;

    struct MockAdapter {
        calls: Vec<String>,
        results: Vec<Result<Vec<Candidate>, ConversionError>>,
    }

    impl ConversionAdapter for MockAdapter {
        fn name(&self) -> &str {
            "mock"
        }
        fn convert(
            &mut self,
            request: &ConversionRequest,
        ) -> Result<Vec<Candidate>, ConversionError> {
            self.calls.push(request.reading.clone());
            let result = if self.results.is_empty() {
                Ok(vec![Candidate {
                    surface: format!("M:{}", request.reading),
                    reading: request.reading.clone(),
                    score: 1.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }])
            } else {
                self.results.remove(0)
            };
            result
        }
    }

    struct FixedTypo {
        result: TypoResult,
    }
    impl TypoEngine for FixedTypo {
        fn suggest(&self, _raw: &str, _original: &str) -> TypoResult {
            self.result.clone()
        }
    }

    fn test_engine(typo: TypoResult) -> Engine {
        let config = Config::default();
        let history = History::in_memory(true, 100);
        Engine::new(
            config,
            Box::new(FixedTypo { result: typo }),
            Box::new(crate::dictionary::MiniDictionary::new()),
            history,
        )
    }

    fn ok_result(generation: u64, outcomes: Vec<Result<Vec<Candidate>, ConversionError>>) -> ConversionResult {
        ConversionResult {
            correction: None,
            generation,
            outcomes: outcomes
                .into_iter()
                .map(|result| AdapterOutcome {
                    result,
                    elapsed_ms: 1.0,
                })
                .collect(),
            elapsed_ms: 2.0,
        }
    }

    fn type_text(engine: &mut Engine, text: &str) {
        for c in text.chars() {
            let out = engine.key(KeyInput::Char(c), 0, 0);
            assert!(out.handled);
        }
    }

    #[test]
    fn literal_romaji_can_reach_correction_but_identifiers_stay_literal() {
        for raw in ["qhenkan", "abc.txt", "https://a.b", "my_var", "FooBar"] {
            let mut engine = test_engine(TypoResult::keep(raw, "mock"));
            type_text(&mut engine, raw);
            let job = engine.key(KeyInput::Space, 0, 50).job;
            assert_eq!(job.is_some(), raw == "qhenkan", "{raw}");
        }
    }

    #[test]
    fn preview_skips_partial_romaji_and_rejects_stale_results() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyou");
        let job = engine.preview(50).unwrap();
        assert_eq!(engine.classification(), InputClass::Composing);
        type_text(&mut engine, "h");
        assert!(engine.preview(110).is_none());
        engine.apply_result(ok_result(job.generation, vec![Ok(vec![])]), 120);
        assert!(engine.candidates().is_empty());
        assert_eq!(engine.preedit(), "きょうh");
        type_text(&mut engine, "a");
        let job = engine.preview(180).unwrap();
        let explicit = engine.key(KeyInput::Space, 0, 181).job.unwrap();
        assert_ne!(job.generation, explicit.generation);
        assert_eq!(engine.classification(), InputClass::Converting);
        engine.apply_result(ok_result(explicit.generation, vec![Ok(vec![])]), 190);
        assert!(!engine.candidates().is_empty());
    }

    #[test]
    fn user_word_wins_even_when_the_model_fills_the_list() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        engine.config.max_candidates = 1;
        engine.replace_dictionary(Box::new(crate::dictionary::MiniDictionary::new()
            .with_user_entries(vec![DictionaryEntry {
                reading: "きょう".into(),
                surface: "登録単語".into(),
                cost: 500,
                source: "user".into(),
            }])));
        type_text(&mut engine, "kyou");
        let job = engine.preview(50).unwrap();
        let model = Candidate {
            reading: "きょう".into(),
            surface: "今日".into(),
            score: 1.0,
            source: "mock".into(),
            typo_confidence: None,
        };
        engine.apply_result(ok_result(job.generation, vec![Ok(vec![model])]), 60);
        assert_eq!(engine.candidates().len(), 1);
        assert_eq!(engine.candidates()[0].surface, "登録単語");
    }

    #[test]
    fn off_mode_passes_keys_through() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        engine.set_mode(Mode::Off);
        assert_eq!(engine.classification(), InputClass::Off);
        let out = engine.key(KeyInput::Char('a'), 0, 0);
        assert!(!out.handled);
        assert_eq!(engine.preedit(), "");
        // Switch key turns composing back on from Off.
        let out = engine.key(KeyInput::Space, MOD_SHIFT, 10);
        assert!(out.handled);
        assert_eq!(engine.classification(), InputClass::Composing);
    }

    #[test]
    fn medium_confidence_presents_correction_near_top_without_auto_commit() {
        let typo = TypoResult {
            decision: TypoDecision::PresentSuggestions,
            original_reading: "へんか".to_string(),
            suggestions: vec![crate::typo::TypoSuggestion {
                reading: "へんかん".to_string(),
                confidence: 0.60,
                reason: "mid".to_string(),
            }],
            model_id: "test".to_string(),
        };
        let mut engine = test_engine(typo);
        type_text(&mut engine, "henkamx");
        let out = engine.key(KeyInput::Space, 0, 1000).job.expect("job");
        assert_eq!(out.requests.len(), 2);
        let events = engine.apply_result(
            ok_result(
                out.generation,
                vec![
                    Ok(vec![Candidate {
                        surface: "変換".to_string(),
                        reading: "へんか".to_string(),
                        score: 1.0,
                        source: "mock".to_string(),
                        typo_confidence: None,
                    }]),
                    Ok(vec![Candidate {
                        surface: "返還".to_string(),
                        reading: "へんかん".to_string(),
                        score: 2.0,
                        source: "mock".to_string(),
                        typo_confidence: None,
                    }]),
                ],
            ),
            1050,
        );
        assert!(events & EVENT_CANDIDATES != 0);
        assert_eq!(engine.candidates()[0].surface, "変換");
        assert_eq!(engine.candidates()[1].source, "mitsume-corrected");
        assert_eq!(engine.candidates()[1].surface, "返還");
        assert!(engine.take_commit().is_none());
    }

    #[test]
    fn direct_and_protected_modes_pass_keys_through() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        engine.set_mode(Mode::Direct);
        let out = engine.key(KeyInput::Char('a'), 0, 0);
        assert!(!out.handled);
        assert_eq!(engine.preedit(), "");

        engine.set_mode(Mode::Composing);
        engine.set_protected(true);
        assert_eq!(engine.classification(), InputClass::Protected);
        let out = engine.key(KeyInput::Char('a'), 0, 0);
        assert!(!out.handled);
        assert_eq!(engine.preedit(), "");
        assert!(engine.candidates().is_empty());
    }

    #[test]
    fn trigger_converts_while_preedit_preserved_and_never_auto_commits() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyou");
        assert_eq!(engine.preedit(), "きょう");
        let out = engine.key(KeyInput::Space, 0, 1000);
        assert!(out.handled);
        let job = out.job.expect("job");
        assert_eq!(job.requests.len(), 1);
        assert_eq!(job.requests[0].reading, "きょう");
        assert_eq!(engine.preedit(), "きょう");
        assert!(engine.candidates().is_empty());
        // No auto commit.
        assert!(engine.take_commit().is_none());

        let events = engine.apply_result(
            ok_result(
                job.generation,
                vec![Ok(vec![Candidate {
                    surface: "今日".to_string(),
                    reading: "きょう".to_string(),
                    score: 2.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }])],
            ),
            1050,
        );
        assert!(events & EVENT_CANDIDATES != 0);
        assert_eq!(engine.candidates()[0].surface, "今日");
        assert!(engine.take_commit().is_none());
        // Select and commit explicitly.
        assert_eq!(engine.commit_selected().as_deref(), Some("今日"));
        assert_eq!(engine.preedit(), "");
        assert!(engine.candidates().is_empty());
    }

    #[test]
    fn low_confidence_keeps_original_high_prefers_correction_without_auto_commit() {
        // Low confidence: KeepOriginal -> correction request not sent.
        let keep = test_engine(TypoResult::keep("へんかん", "mock"));
        let mut keep = keep;
        type_text(&mut keep, "kanji");
        let out = keep.key(KeyInput::Space, 0, 1000).job.expect("job");
        assert_eq!(out.requests.len(), 1);

        // High confidence: two requests at most, correction candidate first.
        let typo = TypoResult {
            decision: TypoDecision::PreferTopCandidate,
            original_reading: "へんかん".to_string(),
            suggestions: vec![crate::typo::TypoSuggestion {
                reading: "へんかん".to_string(),
                confidence: 0.95,
                reason: "test".to_string(),
            }],
            model_id: "test".to_string(),
        };
        let mut high = test_engine(typo);
        type_text(&mut high, "henkamx");
        let out = high.key(KeyInput::Space, 0, 1000).job.expect("job");
        assert!(out.requests.len() <= 2);
        assert_eq!(out.requests[0].reading, "へんか");
        assert_eq!(out.requests[1].reading, "へんかん");
        let events = high.apply_result(
            ok_result(
                out.generation,
                vec![
                    Ok(vec![Candidate {
                        surface: "変換".to_string(),
                        reading: "へんかん".to_string(),
                        score: 1.0,
                        source: "mock".to_string(),
                        typo_confidence: None,
                    }]),
                    Ok(vec![Candidate {
                        surface: "変換".to_string(),
                        reading: "へんかん".to_string(),
                        score: 2.0,
                        source: "mock".to_string(),
                        typo_confidence: None,
                    }]),
                ],
            ),
            1050,
        );
        assert!(events & EVENT_CANDIDATES != 0);
        assert!(high.candidates()[0].source.starts_with("mitsume-corrected"));
        assert!(high.take_commit().is_none(), "high confidence must not auto-commit");
        high.commit_selected();
        assert_eq!(high.history.entries()[0].reading, "typo:へんかん");
        assert_eq!(high.history.score("へんか", "変換", History::now_secs(), false), 0.);
        assert_eq!(high.history.score("へんかん", "変換", History::now_secs(), false), 0.);
    }

    #[test]
    fn alternate_n_reading_remains_selectable() {
        let mut candidates = Vec::new();
        append_fallback(&mut candidates, "konnichiha", "こんいちは");
        assert_eq!(candidates[0].surface, "こんいちは");
        assert_eq!(candidates[1].surface, "こんにちは");
    }

    #[test]
    fn failure_and_expiry_fall_back_to_kana_and_raw() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyou");
        let out = engine.key(KeyInput::Space, 0, 1000).job.expect("job");
        let events = engine.apply_result(
            ok_result(out.generation, vec![Err(ConversionError::Unavailable("no lib".into()))]),
            1050,
        );
        assert!(events & EVENT_FALLBACK != 0);
        assert!(engine.candidates().iter().any(|c| c.surface == "きょう"));
        assert!(engine.candidates().iter().any(|c| c.surface == "kyou"));
        assert!(!engine.candidates().is_empty());
    }

    #[test]
    fn expired_result_discarded_and_fallback_applied() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyou");
        let out = engine.key(KeyInput::Space, 0, 1000).job.expect("job");
        // Deadline is 1250ms.
        let events = engine.apply_result(
            ok_result(
                out.generation,
                vec![Ok(vec![Candidate {
                    surface: "M:今日".to_string(),
                    reading: "きょう".to_string(),
                    score: 1.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }])],
            ),
            1300,
        );
        assert!(events & EVENT_FALLBACK != 0);
        assert!(events & EVENT_STALE_DISCARDED != 0);
        assert!(engine.candidates().iter().all(|c| c.source != "mitsume"));
        assert!(engine.candidates().iter().any(|c| c.surface == "きょう"));
    }

    #[test]
    fn stale_generation_result_discarded_after_typing_continues() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyo");
        let out = engine.key(KeyInput::Space, 0, 1000).job.expect("job");
        type_text(&mut engine, "u");
        let events = engine.apply_result(
            ok_result(
                out.generation,
                vec![Ok(vec![Candidate {
                    surface: "今日".to_string(),
                    reading: "きょ".to_string(),
                    score: 1.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }])],
            ),
            1050,
        );
        assert_eq!(events, EVENT_STALE_DISCARDED);
        assert!(engine.candidates().is_empty());
        assert_eq!(engine.preedit(), "きょう");
    }

    #[test]
    fn cancel_restores_original_raw_preedit() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyou");
        let out = engine.key(KeyInput::Space, 0, 1000).job.expect("job");
        engine.apply_result(
            ok_result(
                out.generation,
                vec![Ok(vec![Candidate {
                    surface: "今日".to_string(),
                    reading: "きょう".to_string(),
                    score: 1.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }])],
            ),
            1050,
        );
        assert_eq!(engine.preedit(), "きょう");
        let out = engine.key(KeyInput::Escape, 0, 1060);
        assert!(out.handled);
        assert_eq!(engine.preedit(), "kyou");
        assert!(engine.candidates().is_empty());
        assert_eq!(engine.raw(), "kyou");
        // Second Escape clears preserving nothing committed.
        let out = engine.key(KeyInput::Escape, 0, 1070);
        assert!(out.handled);
        assert_eq!(engine.preedit(), "");
    }

    #[test]
    fn switch_key_uses_us_layout_shift_space_and_does_not_lose_preedit() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyo");
        let preedit = engine.preedit();
        let out = engine.key(KeyInput::Space, MOD_SHIFT, 1000);
        assert!(out.handled);
        assert_eq!(engine.preedit(), preedit);
        // Empty composition toggles to direct mode.
        engine.key(KeyInput::Escape, 0, 1010);
        engine.key(KeyInput::Escape, 0, 1020);
        assert_eq!(engine.preedit(), "");
        let out = engine.key(KeyInput::Space, MOD_SHIFT, 1030);
        assert!(out.handled);
        assert_eq!(engine.classification(), InputClass::Direct);
    }

    #[test]
    fn non_kana_literal_input_stays_literal() {
        let mut engine = test_engine(TypoResult::keep("https", "mock"));
        type_text(&mut engine, "https://example.invalid/abc");
        let out = engine.key(KeyInput::Space, 0, 1000);
        assert!(out.handled);
        assert!(out.job.is_none());
        assert!(engine.candidates().iter().any(|c| c.surface == "https://example.invalid/abc"));
    }

    #[test]
    fn selected_surface_is_promoted_before_truncation_unless_disabled() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        engine.config.max_candidates = 1;
        engine.history_mut().record("きょう", "今日", History::now_secs(), false);
        for (enabled, expected) in [(true, "今日"), (false, "京")] {
            engine.history_mut().set_enabled(enabled);
            type_text(&mut engine, "kyou");
            let job = engine.key(KeyInput::Space, 0, 100).job.unwrap();
            let model = Candidate {
                reading: "きょう".into(), surface: "京".into(), score: 1.0,
                source: "mock".into(), typo_confidence: None,
            };
            engine.apply_result(ok_result(job.generation, vec![Ok(vec![model])]), 110);
            assert_eq!(engine.candidates()[0].surface, expected);
            engine.reset_composition();
        }
    }

    #[test]
    fn history_records_explicit_commit_and_skips_protected() {
        let mut engine = test_engine(TypoResult::keep("きょう", "mock"));
        type_text(&mut engine, "kyou");
        let out = engine.key(KeyInput::Space, 0, 1000).job.expect("job");
        engine.apply_result(
            ok_result(
                out.generation,
                vec![Ok(vec![Candidate {
                    surface: "今日".to_string(),
                    reading: "きょう".to_string(),
                    score: 1.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }])],
            ),
            1050,
        );
        assert_eq!(engine.commit_selected().as_deref(), Some("今日"));
        assert_eq!(engine.history().entries().len(), 1);
        assert_eq!(engine.history().entries()[0].surface, "今日");

        engine.set_protected(true);
        engine.set_protected(false);
        type_text(&mut engine, "kyou");
        let out = engine.key(KeyInput::Space, 0, 2000).job.expect("job");
        engine.apply_result(
            ok_result(
                out.generation,
                vec![Ok(vec![Candidate {
                    surface: "今日".to_string(),
                    reading: "きょう".to_string(),
                    score: 1.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }])],
            ),
            2050,
        );
        engine.set_protected(true);
        assert!(engine.commit_selected().is_none());
        assert_eq!(engine.history().entries().len(), 1);
    }
}

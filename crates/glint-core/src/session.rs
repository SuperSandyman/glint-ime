//! Combines the synchronous engine with the background conversion runtime.

use std::time::{Duration, Instant};

use crate::config::Config;
use crate::conversion::ConversionAdapter;
use crate::dictionary::DictionaryLookup;
use crate::engine::Engine;
use crate::history::History;
use crate::runtime::ConversionRuntime;
use crate::types::{Candidate, InputClass, KeyInput, Mode};
use crate::typo::TypoEngine;

pub struct Session {
    engine: Engine,
    runtime: ConversionRuntime,
    /// Events produced synchronously by `key()` (e.g. literal/non-kana
    /// fallback candidates, selection changes, cancel) and delivered on the
    /// next `poll()` so the UI never misses them (W7 integration fix).
    pending_events: u32,
}

impl Session {
    pub fn new(
        config: Config,
        adapter: Box<dyn ConversionAdapter + Send>,
        typo: Box<dyn TypoEngine + Send>,
        dictionary: Box<dyn DictionaryLookup + Send>,
        history: History,
    ) -> Self {
        let queue_capacity = 16;
        Self {
            engine: Engine::new(config, typo, dictionary, history),
            runtime: ConversionRuntime::new(adapter, queue_capacity),
            pending_events: 0,
        }
    }

    pub fn key(&mut self, key: KeyInput, modifiers: u32, now_ms: u64) -> bool {
        let generation = self.generation();
        let result = self.engine.key(key, modifiers, now_ms);
        if let Some(job) = result.job {
            self.runtime.submit(job);
        } else if self.generation() != generation {
            self.runtime.cancel();
        }
        self.pending_events |= result.events;
        result.handled
    }

    pub fn preview(&mut self, now_ms: u64) {
        if let Some(job) = self.engine.preview(now_ms) {
            self.runtime.enqueue(job, true);
        }
    }

    /// Non-blocking poll: advances deadlines and drains completed conversion
    /// results. Must be called from the UI event loop timer, never blocks.
    pub fn poll(&mut self, now_ms: u64) -> u32 {
        let mut events = std::mem::take(&mut self.pending_events);
        let tick = self.engine.tick(now_ms);
        if tick != 0 { self.runtime.cancel(); }
        events |= tick;
        while let Some(result) = self.runtime.try_recv() {
            events |= self.engine.apply_result(result, now_ms);
        }
        events
    }

    /// Convenience for CLI/headless usage: poll until conversion settles or
    /// the given timeout elapses. Never used by the Fcitx5 addon.
    pub fn wait_for_idle(&mut self, start_now_ms: u64, timeout: Duration) -> u32 {
        let started = Instant::now();
        let mut events = 0;
        loop {
            events |= self.poll(start_now_ms.saturating_add(started.elapsed().as_millis() as u64));
            if !self.is_converting() || !self.candidates().is_empty() || started.elapsed() >= timeout {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        events
    }

    pub fn preedit(&self) -> String {
        self.engine.preedit()
    }

    pub fn raw(&self) -> &str {
        self.engine.raw()
    }

    pub fn reading(&self) -> &str {
        self.engine.reading()
    }

    pub fn candidates(&self) -> &[Candidate] {
        self.engine.candidates()
    }

    pub fn selected_index(&self) -> usize {
        self.engine.selected_index()
    }

    pub fn select(&mut self, index: usize) -> bool {
        self.engine.select(index)
    }

    pub fn select_next(&mut self) -> bool {
        self.engine.select_next()
    }

    pub fn select_prev(&mut self) -> bool {
        self.engine.select_prev()
    }

    pub fn commit_selected(&mut self) -> Option<String> {
        let committed = self.engine.commit_selected();
        if committed.is_some() {
            self.runtime.cancel();
        }
        committed
    }

    pub fn commit_current(&mut self) -> Option<String> {
        self.runtime.cancel();
        self.engine.commit_current()
    }

    pub fn cancel(&mut self, now_ms: u64) -> bool {
        self.runtime.cancel();
        self.engine.cancel(now_ms)
    }

    pub fn take_commit(&mut self) -> Option<String> {
        self.engine.take_commit()
    }

    pub fn classification(&self) -> InputClass {
        self.engine.classification()
    }

    pub fn mode(&self) -> Mode {
        self.engine.mode()
    }

    pub fn set_mode(&mut self, mode: Mode) {
        let generation = self.generation();
        self.engine.set_mode(mode);
        if self.generation() != generation {
            self.runtime.cancel();
        }
    }

    pub fn set_protected(&mut self, protected: bool) {
        let generation = self.generation();
        if protected {
            self.runtime.cancel();
        }
        self.engine.set_protected(protected);
        if self.generation() != generation {
            self.runtime.cancel();
        }
    }

    pub fn is_protected(&self) -> bool {
        self.engine.is_protected()
    }

    pub fn is_converting(&self) -> bool {
        self.engine.is_converting()
    }

    pub fn generation(&self) -> u64 {
        self.engine.generation()
    }

    pub fn set_context(&mut self, context: &str) {
        let generation = self.generation();
        self.engine.set_context(context);
        if self.generation() != generation {
            self.runtime.cancel();
        }
    }

    /// Reset on focus movement or input-method switching. Returns the string
    /// committed by the reset (if any) and discards all in-flight results.
    pub fn reset(&mut self) -> Option<String> {
        self.runtime.cancel();
        let committed = self.engine.reset();
        if committed.is_some() {
            self.pending_events |= crate::types::EVENT_COMMIT | crate::types::EVENT_CANDIDATES;
        }
        committed
    }

    /// Explicit blocking shutdown (CLI/tests). Dropping a `Session` is
    /// non-blocking and never joins a running inference worker.
    pub fn shutdown(&mut self) {
        self.runtime.shutdown();
    }

    pub fn update_config(&mut self, config: Config) {
        self.engine.update_config(config);
    }

    pub fn replace_dictionary(&mut self, dictionary: Box<dyn DictionaryLookup + Send>) {
        self.engine.replace_dictionary(dictionary);
    }

    pub fn replace_adapter(&mut self, adapter: Box<dyn ConversionAdapter + Send>) {
        self.runtime.replace_adapter(adapter);
    }

    pub fn config(&self) -> &Config {
        self.engine.config()
    }

    pub fn history(&self) -> &History {
        self.engine.history()
    }

    pub fn history_mut(&mut self) -> &mut History {
        self.engine.history_mut()
    }

    pub fn last_fallback_reason(&self) -> Option<&str> {
        self.engine.last_fallback_reason()
    }

    pub fn queue_len(&self) -> usize {
        self.runtime.queue_len()
    }

    pub fn dropped_jobs(&self) -> u64 {
        self.runtime.dropped_jobs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::UnavailableAdapter;
    use crate::dictionary::MiniDictionary;
    use crate::typo::{HeuristicTypo, TypoResult};
    use crate::types::EVENT_FALLBACK;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct MockAdapter {
        calls: Arc<AtomicUsize>,
    }
    impl ConversionAdapter for MockAdapter {
        fn name(&self) -> &str {
            "mock"
        }
        fn convert(
            &mut self,
            request: &crate::types::ConversionRequest,
        ) -> Result<Vec<crate::types::Candidate>, crate::types::ConversionError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![crate::types::Candidate {
                surface: format!("M:{}", request.reading),
                reading: request.reading.clone(),
                score: 1.0,
                source: "mitsume".to_string(),
                typo_confidence: None,
            }])
        }
    }

    #[test]
    fn session_runs_conversion_on_worker_and_never_auto_commits() {
        let calls = Arc::new(AtomicUsize::new(0));
        let config = Config::default();
        let mut session = Session::new(
            config,
            Box::new(MockAdapter {
                calls: Arc::clone(&calls),
            }),
            Box::new(HeuristicTypo::default()),
            Box::new(MiniDictionary::new()),
            History::in_memory(true, 100),
        );
        for c in "kyou".chars() {
            assert!(session.key(KeyInput::Char(c), 0, 0));
        }
        assert_eq!(session.preedit(), "きょう");
        assert!(session.key(KeyInput::Space, 0, 100));
        assert!(session.is_converting());
        assert!(session.candidates().is_empty());
        let events = session.wait_for_idle(100, Duration::from_secs(2));
        assert!(events & crate::types::EVENT_CANDIDATES != 0);
        assert!(session.candidates().iter().any(|c| c.surface == "M:きょう"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(session.take_commit().is_none());
        assert_eq!(session.commit_selected().as_deref(), Some("M:きょう"));
        let _ = TypoResult::keep("きょう", "test");
    }

    #[test]
    fn unavailable_backend_falls_back_within_poll() {
        let mut session = Session::new(
            Config::default(),
            Box::new(UnavailableAdapter::new("missing lib")),
            Box::new(HeuristicTypo::default()),
            Box::new(MiniDictionary::new()),
            History::in_memory(true, 100),
        );
        for c in "kyou".chars() {
            session.key(KeyInput::Char(c), 0, 0);
        }
        session.key(KeyInput::Space, 0, 100);
        let events = session.wait_for_idle(100, Duration::from_secs(2));
        assert!(events & EVENT_FALLBACK != 0);
        assert!(session.candidates().iter().any(|c| c.surface == "今日"));
        assert!(session.candidates().iter().any(|c| c.surface == "きょう"));
        assert!(session.candidates().iter().any(|c| c.surface == "kyou"));
    }
}

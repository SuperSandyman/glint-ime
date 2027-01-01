//! Stability and async-race regression tests for the headless IME core.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use glint_core::conversion::ConversionAdapter;
use glint_core::dictionary::MiniDictionary;
use glint_core::engine::Engine;
use glint_core::history::History;
use glint_core::runtime::{AdapterOutcome, ConversionJob, ConversionResult};
use glint_core::session::Session;
use glint_core::types::{
    Candidate, ConversionError, ConversionRequest, InputClass, KeyInput, Mode,
    EVENT_CANDIDATES, EVENT_FALLBACK, EVENT_STALE_DISCARDED, MOD_CTRL, MOD_SHIFT,
};
use glint_core::typo::HeuristicTypo;
use glint_core::Config;

fn build_engine() -> Engine {
    let mut config = Config::default();
    config.preview_count = 0;
    config.history_enabled = false;
    Engine::new(
        config,
        Box::new(HeuristicTypo::default()),
        Box::new(MiniDictionary::new()),
        History::in_memory(false, 100),
    )
}

fn fake_result(job: &ConversionJob, prefix: &str) -> ConversionResult {
    let outcomes = job
        .requests
        .iter()
        .map(|request| {
            let candidates = if glint_core::romaji::is_kana_reading(&request.reading) {
                vec![Candidate {
                    surface: format!("{prefix}-{}-{}", job.generation, request.reading),
                    reading: request.reading.clone(),
                    score: 1.0,
                    source: "mock".to_string(),
                    typo_confidence: None,
                }]
            } else {
                Vec::new()
            };
            AdapterOutcome {
                result: Ok(candidates),
                elapsed_ms: 1.0,
            }
        })
        .collect();
    ConversionResult {
        correction: None,
        generation: job.generation,
        outcomes,
        elapsed_ms: 1.0,
    }
}

fn type_text(engine: &mut Engine, text: &str) {
    for c in text.chars() {
        assert!(engine.key(KeyInput::Char(c), 0, 0).handled);
    }
}

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e3779b97f4a7c15)
    }
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 33) % n
    }
}

const FUZZ_CHARS: &[char] = &[
    'a', 'i', 'u', 'e', 'o', 'k', 's', 't', 'n', 'y', 'h', 'm', 'r', 'w', 'g', 'z', 'q', '.',
    '-', '!', '1', 'A', '_',
];

fn random_key(rng: &mut Lcg) -> (KeyInput, u32) {
    match rng.below(22) {
        0..=9 => (
            KeyInput::Char(FUZZ_CHARS[rng.below(FUZZ_CHARS.len() as u64) as usize]),
            0,
        ),
        10 => (KeyInput::Space, 0),
        11 => (KeyInput::Enter, 0),
        12 => (KeyInput::Escape, 0),
        13 => (KeyInput::Backspace, 0),
        14 => (KeyInput::Up, 0),
        15 => (KeyInput::Down, 0),
        16 => (KeyInput::Left, 0),
        17 => (KeyInput::Right, 0),
        18 => (KeyInput::Tab, 0),
        19 => (KeyInput::Space, MOD_SHIFT),
        20 => (KeyInput::Space, MOD_CTRL),
        _ => (KeyInput::Char(' '), 0),
    }
}

fn assert_uncommitted_empty(engine: &Engine) {
    assert_eq!(engine.preedit(), "");
    assert_eq!(engine.raw(), "");
    assert!(engine.candidates().is_empty());
    assert!(!engine.is_converting());
}

fn assert_no_stale_candidates(engine: &Engine) {
    assert!(
        engine
            .candidates()
            .iter()
            .all(|c| !c.surface.contains("STALE-CANDIDATE")),
        "stale candidate leaked: {:?}",
        engine.candidates()
    );
}

fn apply_stale_result(engine: &mut Engine, prior: &ConversionJob, now: u64) {
    let before_candidates = engine.candidates().to_vec();
    let events = engine.apply_result(fake_result(prior, "STALE-CANDIDATE"), now);
    assert!(events & EVENT_STALE_DISCARDED != 0);
    assert_eq!(engine.candidates(), before_candidates.as_slice());
    assert_no_stale_candidates(engine);
    assert!(engine.take_commit().is_none());
}

#[test]
fn deterministic_random_key_sequences_never_panic_and_settle() {
    let seeds = [
        0x2026_1123_u64,
        0x0000_0001_u64,
        0xdead_beef_u64,
        0x5eed_1234_u64,
    ];
    let mut sequence_count = 0usize;
    for seed in seeds {
        let mut rng = Lcg::new(seed);
        for seq in 0..100usize {
            sequence_count += 1;
            let mut engine = build_engine();
            let mut now = 0u64;
            let mut prior_job: Option<ConversionJob> = None;

            // Deterministically exercise protected passthrough on every 10th
            // sequence, including the configured switch key.
            if seq % 10 == 0 {
                engine.set_protected(true);
                assert_eq!(engine.classification(), InputClass::Protected);
                for (key, mods) in [
                    (KeyInput::Char('a'), 0),
                    (KeyInput::Space, MOD_SHIFT),
                    (KeyInput::Space, 0),
                    (KeyInput::Enter, 0),
                    (KeyInput::Escape, 0),
                ] {
                    let out = engine.key(key, mods, now);
                    now += 1;
                    assert!(!out.handled);
                    assert!(out.job.is_none());
                    assert_eq!(engine.preedit(), "");
                    assert_eq!(engine.raw(), "");
                    assert!(engine.candidates().is_empty());
                    assert!(engine.take_commit().is_none());
                }
                engine.set_protected(false);
            }

            // Deterministically exercise direct passthrough and the switch key.
            if seq % 11 == 0 && !engine.is_protected() {
                let out = engine.key(KeyInput::Space, MOD_SHIFT, now);
                now += 1;
                assert!(out.handled);
                assert_eq!(engine.mode(), Mode::Direct);
                for (key, mods) in [
                    (KeyInput::Char('a'), 0),
                    (KeyInput::Space, 0),
                    (KeyInput::Enter, 0),
                    (KeyInput::Escape, 0),
                ] {
                    let out = engine.key(key, mods, now);
                    now += 1;
                    assert!(!out.handled);
                    assert!(out.job.is_none());
                    assert_eq!(engine.preedit(), "");
                    assert!(engine.candidates().is_empty());
                }
                let out = engine.key(KeyInput::Space, MOD_SHIFT, now);
                now += 1;
                assert!(out.handled);
                assert_eq!(engine.mode(), Mode::Composing);
            }

            let len = 1 + rng.below(30) as usize;
            for _ in 0..len {
                if rng.below(24) == 0 {
                    let next = !engine.is_protected();
                    engine.set_protected(next);
                    if next {
                        assert_eq!(engine.classification(), InputClass::Protected);
                        assert_eq!(engine.preedit(), "");
                        assert!(engine.candidates().is_empty());
                    } else {
                        assert_eq!(engine.classification(), InputClass::Composing);
                    }
                }
                let (key, mods) = random_key(&mut rng);
                let was_protected = engine.is_protected();
                let before_preedit = engine.preedit();
                let before_raw = engine.raw().to_string();
                let before_mode = engine.mode();
                let before_class = engine.classification();
                let before_gen = engine.generation();
                let before_converting = engine.is_converting();
                let before_candidates_empty = engine.candidates().is_empty();
                let is_switch = engine.config().matches_switch_key(&key, mods);

                let outcome = engine.key(key, mods, now);
                now += 1;
                if let Some(commit) = engine.take_commit() {
                    assert!(
                        !commit.contains("STALE-CANDIDATE"),
                        "stale result committed: {commit}"
                    );
                }

                assert!(outcome.job.is_none() || !was_protected);
                if was_protected {
                    assert!(!outcome.handled);
                    assert!(outcome.job.is_none());
                    assert_eq!(engine.preedit(), "");
                    assert_eq!(engine.raw(), "");
                    assert!(engine.candidates().is_empty());
                    assert_eq!(engine.generation(), before_gen);
                    continue;
                }

                if is_switch {
                    assert!(outcome.handled);
                    assert!(outcome.job.is_none());
                    assert_eq!(engine.generation(), before_gen);
                    if matches!(before_class, InputClass::Off | InputClass::Direct) {
                        assert_eq!(engine.mode(), Mode::Composing);
                    } else if before_class == InputClass::Composing
                        && !before_converting
                        && before_raw.is_empty()
                        && before_candidates_empty
                    {
                        assert_eq!(engine.mode(), Mode::Direct);
                    } else {
                        assert_eq!(engine.mode(), before_mode);
                        assert_eq!(engine.raw(), before_raw);
                        assert_eq!(engine.preedit(), before_preedit);
                    }
                    continue;
                }

                if matches!(before_class, InputClass::Direct | InputClass::Off) {
                    assert!(!outcome.handled);
                    assert!(outcome.job.is_none());
                    assert_eq!(engine.generation(), before_gen);
                    assert_eq!(engine.preedit(), "");
                    continue;
                }

                if let Some(job) = outcome.job {
                    if rng.below(2) == 0 {
                        if let Some(prior) = &prior_job {
                            apply_stale_result(&mut engine, prior, now);
                        }
                    }
                    let events = engine.apply_result(fake_result(&job, "MODEL"), now);
                    assert!(events & EVENT_CANDIDATES != 0);
                    assert!(engine.take_commit().is_none());
                    prior_job = Some(job);
                } else if engine.generation() != before_gen && rng.below(2) == 0 {
                    if let Some(prior) = &prior_job {
                        apply_stale_result(&mut engine, prior, now);
                    }
                }
            }

            // Enter/Escape must eventually leave no uncommitted state, and a
            // delayed old-generation result must never revive or commit it.
            for _ in 0..2 {
                if engine.preedit().is_empty()
                    && engine.raw().is_empty()
                    && engine.candidates().is_empty()
                    && !engine.is_converting()
                {
                    break;
                }
                let out = engine.key(KeyInput::Enter, 0, now);
                now += 1;
                assert!(out.job.is_none());
                if let Some(commit) = engine.take_commit() {
                    assert!(!commit.contains("STALE-CANDIDATE"));
                }
            }
            for _ in 0..2 {
                if engine.preedit().is_empty()
                    && engine.raw().is_empty()
                    && engine.candidates().is_empty()
                    && !engine.is_converting()
                {
                    break;
                }
                let out = engine.key(KeyInput::Escape, 0, now);
                now += 1;
                assert!(out.job.is_none());
                if let Some(commit) = engine.take_commit() {
                    assert!(!commit.contains("STALE-CANDIDATE"));
                }
            }
            if let Some(prior) = &prior_job {
                apply_stale_result(&mut engine, prior, now);
            }
            assert_uncommitted_empty(&engine);
            assert_no_stale_candidates(&engine);
        }
    }
    assert!(sequence_count >= 300);
    assert_eq!(sequence_count, 400);
}

#[test]
fn out_of_order_new_generation_wins_and_old_result_is_not_committed() {
    let mut engine = build_engine();
    type_text(&mut engine, "kyou");
    let job1 = engine.key(KeyInput::Space, 0, 1000).job.expect("first job");
    type_text(&mut engine, "a");
    let job2 = engine.key(KeyInput::Space, 0, 1100).job.expect("second job");
    assert!(job2.generation > job1.generation);

    let new_events = engine.apply_result(fake_result(&job2, "NEW"), 1150);
    assert!(new_events & EVENT_CANDIDATES != 0);
    assert!(engine.candidates().iter().any(|c| c.surface.starts_with("NEW-")));
    assert!(engine.take_commit().is_none());

    let stale_events = engine.apply_result(fake_result(&job1, "OLD"), 1160);
    assert_eq!(stale_events, EVENT_STALE_DISCARDED);
    assert!(engine.candidates().iter().any(|c| c.surface.starts_with("NEW-")));
    assert!(engine.candidates().iter().all(|c| !c.surface.starts_with("OLD-")));
    assert!(engine.take_commit().is_none());
    let committed = engine.commit_selected().expect("commit new candidate");
    assert!(committed.starts_with("NEW-"));
}

struct GateState {
    started: usize,
    finished: usize,
    released: bool,
}

struct Gate {
    state: Mutex<GateState>,
    condvar: Condvar,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GateState {
                started: 0,
                finished: 0,
                released: false,
            }),
            condvar: Condvar::new(),
        })
    }

    fn wait_started(&self, at_least: usize, timeout: Duration) -> bool {
        self.wait_for(|state| state.started >= at_least, timeout)
    }

    fn wait_finished(&self, at_least: usize, timeout: Duration) -> bool {
        self.wait_for(|state| state.finished >= at_least, timeout)
    }

    fn wait_for(&self, ready: impl Fn(&GateState) -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !ready(&state) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let (next, wait) = self
                .condvar
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if wait.timed_out() && !ready(&state) {
                return false;
            }
        }
        true
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.released = true;
        self.condvar.notify_all();
    }

    fn finished(&self) -> usize {
        self.state.lock().map(|s| s.finished).unwrap_or(0)
    }
}

struct GatedAdapter {
    gate: Arc<Gate>,
}

impl ConversionAdapter for GatedAdapter {
    fn name(&self) -> &str {
        "gated"
    }

    fn convert(
        &mut self,
        request: &ConversionRequest,
    ) -> Result<Vec<Candidate>, ConversionError> {
        {
            let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
            state.started += 1;
            self.gate.condvar.notify_all();
        }
        let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        while !state.released {
            let (next, wait) = self
                .gate
                .condvar
                .wait_timeout(state, Duration::from_secs(2))
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if wait.timed_out() {
                break;
            }
        }
        state.finished += 1;
        self.gate.condvar.notify_all();
        drop(state);
        Ok(vec![Candidate {
            surface: format!("GATED-{}", request.reading),
            reading: request.reading.clone(),
            score: 1.0,
            source: "mitsume".to_string(),
            typo_confidence: None,
        }])
    }
}

fn build_session_with_gate(deadline_ms: u64, gate: &Arc<Gate>) -> Session {
    let mut config = Config::default();
    config.deadline_ms = deadline_ms;
    config.preview_count = 0;
    config.history_enabled = false;
    Session::new(
        config,
        Box::new(GatedAdapter {
            gate: Arc::clone(gate),
        }),
        Box::new(HeuristicTypo::default()),
        Box::new(MiniDictionary::new()),
        History::in_memory(false, 100),
    )
}

fn start_blocked_conversion(session: &mut Session, gate: &Arc<Gate>, now_ms: u64) {
    for c in "kyou".chars() {
        assert!(session.key(KeyInput::Char(c), 0, now_ms));
    }
    assert_eq!(session.preedit(), "きょう");
    assert!(session.key(KeyInput::Space, 0, now_ms + 10));
    assert!(session.is_converting());
    assert!(session.candidates().is_empty());
    assert!(gate.wait_started(1, Duration::from_secs(2)));
}

fn poll_until_stale(session: &mut Session, now_ms: u64) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = 0u32;
    loop {
        events |= session.poll(now_ms);
        if events & EVENT_STALE_DISCARDED != 0 {
            return events;
        }
        if Instant::now() >= deadline {
            return events;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn delayed_result_after_cancel_is_not_applied_or_committed() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(5_000, &gate);
    start_blocked_conversion(&mut session, &gate, 100);
    assert!(session.cancel(120));
    assert_eq!(session.preedit(), "kyou");
    assert!(session.candidates().is_empty());

    gate.release();
    let events = poll_until_stale(&mut session, 200);
    assert!(events & EVENT_STALE_DISCARDED != 0);
    assert!(session.candidates().is_empty());
    assert!(session.candidates().iter().all(|c| !c.surface.contains("GATED")));
    assert_eq!(session.preedit(), "kyou");
    assert!(session.take_commit().is_none());
}

#[test]
fn delayed_result_after_reset_is_not_applied_or_committed() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(5_000, &gate);
    start_blocked_conversion(&mut session, &gate, 100);
    let committed = session.reset();
    assert_eq!(committed.as_deref(), Some("きょう"));
    assert_eq!(session.take_commit().as_deref(), Some("きょう"));
    assert!(session.candidates().is_empty());

    gate.release();
    let events = poll_until_stale(&mut session, 200);
    assert!(events & EVENT_STALE_DISCARDED != 0);
    assert!(session.candidates().is_empty());
    assert_eq!(session.preedit(), "");
    assert!(session.take_commit().is_none());
}

#[test]
fn delayed_result_after_protected_is_not_applied_or_committed() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(5_000, &gate);
    start_blocked_conversion(&mut session, &gate, 100);
    session.set_protected(true);
    assert_eq!(session.classification(), InputClass::Protected);
    assert_eq!(session.preedit(), "");
    assert!(session.candidates().is_empty());

    gate.release();
    let events = poll_until_stale(&mut session, 200);
    assert!(events & EVENT_STALE_DISCARDED != 0);
    assert_eq!(session.preedit(), "");
    assert!(session.candidates().is_empty());
    assert!(session.take_commit().is_none());
    session.set_protected(false);
    assert_eq!(session.classification(), InputClass::Composing);
    assert!(session.candidates().is_empty());
    assert!(session.take_commit().is_none());
}

#[test]
fn delayed_result_after_context_focus_switch_is_not_applied_or_committed() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(5_000, &gate);
    start_blocked_conversion(&mut session, &gate, 100);
    let before_generation = session.generation();
    session.set_context("別のフィールド");
    assert!(session.generation() != before_generation);
    assert_eq!(session.preedit(), "きょう");
    assert!(session.candidates().is_empty());

    gate.release();
    let events = poll_until_stale(&mut session, 200);
    assert!(events & EVENT_STALE_DISCARDED != 0);
    assert!(session.candidates().is_empty());
    assert_eq!(session.preedit(), "きょう");
    assert!(session.take_commit().is_none());
    assert_eq!(session.commit_current().as_deref(), Some("きょう"));
    assert!(!session
        .take_commit()
        .map(|s| s.contains("GATED"))
        .unwrap_or(false));
}

#[test]
fn delayed_result_after_direct_mode_switch_is_not_applied_or_committed() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(5_000, &gate);
    start_blocked_conversion(&mut session, &gate, 100);
    session.set_mode(Mode::Direct);
    assert_eq!(session.classification(), InputClass::Direct);
    assert_eq!(session.preedit(), "");
    assert!(session.candidates().is_empty());

    gate.release();
    let events = poll_until_stale(&mut session, 200);
    assert!(events & EVENT_STALE_DISCARDED != 0);
    assert_eq!(session.preedit(), "");
    assert!(session.candidates().is_empty());
    assert!(session.take_commit().is_none());
}

#[test]
fn deadline_expiry_falls_back_and_discards_late_result() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(200, &gate);
    start_blocked_conversion(&mut session, &gate, 1000);
    let events = session.poll(1300);
    assert!(events & EVENT_FALLBACK != 0);
    assert!(events & EVENT_STALE_DISCARDED != 0);
    assert!(session.candidates().iter().all(|c| !c.surface.contains("GATED")));
    assert!(session.candidates().iter().any(|c| c.surface == "きょう"));
    assert!(session.candidates().iter().any(|c| c.surface == "kyou"));

    gate.release();
    let late_events = poll_until_stale(&mut session, 1310);
    assert!(late_events & EVENT_STALE_DISCARDED != 0);
    assert!(session.candidates().iter().all(|c| !c.surface.contains("GATED")));
    assert!(session.candidates().iter().any(|c| c.surface == "きょう"));
    assert!(session.take_commit().is_none());

    // The session and worker remain usable for the next job.
    assert!(session.reset().is_some());
    let _ = session.take_commit();
    let _ = session.poll(1990);
    for c in "ka".chars() {
        assert!(session.key(KeyInput::Char(c), 0, 2000));
    }
    assert!(session.key(KeyInput::Space, 0, 2010));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut next_events = 0u32;
    while !session.candidates().iter().any(|c| c.surface.contains("GATED"))
        && Instant::now() < deadline
    {
        next_events |= session.poll(2050);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(next_events & EVENT_CANDIDATES != 0);
    assert!(session.candidates().iter().any(|c| c.surface.contains("GATED")));
}

#[test]
fn session_drop_is_non_blocking_while_conversion_runs() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(5_000, &gate);
    start_blocked_conversion(&mut session, &gate, 100);
    let started = Instant::now();
    drop(session);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "Session drop must not join inference, took {elapsed:?}"
    );
    assert_eq!(gate.finished(), 0);
    gate.release();
    assert!(gate.wait_finished(1, Duration::from_secs(2)));
}

#[test]
fn session_explicit_shutdown_waits_for_conversion() {
    let gate = Gate::new();
    let mut session = build_session_with_gate(5_000, &gate);
    start_blocked_conversion(&mut session, &gate, 100);
    let releaser = {
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            gate.release();
        })
    };
    session.shutdown();
    assert_eq!(gate.finished(), 1);
    releaser.join().unwrap();
}

#[test]
fn reset_commits_preedit_and_invalidates_pending_results() {
    let mut engine = build_engine();
    type_text(&mut engine, "kyou");
    let job = engine.key(KeyInput::Space, 0, 100).job.expect("job");
    let before = engine.generation();
    assert_eq!(engine.reset().as_deref(), Some("きょう"));
    assert!(engine.generation() != before);
    assert_eq!(engine.take_commit().as_deref(), Some("きょう"));
    let events = engine.apply_result(fake_result(&job, "LATE"), 200);
    assert_eq!(events, EVENT_STALE_DISCARDED);
    assert!(engine.candidates().is_empty());
    assert_eq!(engine.preedit(), "");
    assert!(engine.take_commit().is_none());

    // Protected reset clears without committing.
    type_text(&mut engine, "kyou");
    engine.set_protected(true);
    assert_eq!(engine.reset(), None);
    assert_eq!(engine.preedit(), "");
    assert!(engine.take_commit().is_none());
    assert_eq!(engine.classification(), InputClass::Protected);
}

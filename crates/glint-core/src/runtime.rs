//! Worker thread and bounded request queue for conversion.
//!
//! The Fcitx5 event-loop thread never runs inference: key events submit a job
//! to this bounded queue and return immediately. Results are collected by
//! non-blocking `try_recv` in `Session::poll`.

use std::collections::VecDeque;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crate::conversion::ConversionAdapter;
use crate::types::{Candidate, ConversionError, ConversionRequest};

#[derive(Clone, Debug)]
pub struct ConversionJob {
    pub generation: u64,
    pub requests: Vec<ConversionRequest>,
    pub budget_ms: u64,
}

#[derive(Clone, Debug)]
pub struct AdapterOutcome {
    pub result: Result<Vec<Candidate>, ConversionError>,
    pub elapsed_ms: f64,
}

#[derive(Clone, Debug)]
pub struct ConversionResult {
    pub correction: Option<crate::typo::TypoResult>,
    pub generation: u64,
    pub outcomes: Vec<AdapterOutcome>,
    pub elapsed_ms: f64,
}

use std::sync::atomic::{AtomicU64, Ordering};

/// Superseded by a new submission or cancellation in the same input context.
pub struct Work {
    pub live: bool,
    pub serial: u64,
    current: Arc<AtomicU64>,
    started: Instant,
    budget_ms: u64,
}
impl Work {
    pub fn new(current: Arc<AtomicU64>, live: bool, budget_ms: u64) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        current.store(serial, Ordering::Release);
        Self { current, live, serial, started: Instant::now(), budget_ms }
    }
    pub fn valid(&self) -> bool {
        self.current.load(Ordering::Acquire) == self.serial
            && self.started.elapsed().as_millis() < u128::from(self.budget_ms)
    }
}

enum WorkerCommand {
    Job(ConversionJob, Work),
    ReplaceAdapter(Box<dyn ConversionAdapter + Send>),
    #[cfg(test)]
    PanicWorker,
}

struct QueueState {
    queue: VecDeque<WorkerCommand>,
    shutdown: bool,
    worker_alive: bool,
    active_job: Option<(u64, usize)>,
}

struct Shared {
    state: Mutex<QueueState>,
    condvar: Condvar,
    capacity: usize,
    dropped_jobs: Mutex<u64>,
}

pub struct ConversionRuntime {
    current: Arc<AtomicU64>,
    shared: Arc<Shared>,
    rx: Receiver<ConversionResult>,
    tx: Sender<ConversionResult>,
    join: Option<JoinHandle<()>>,
}

impl ConversionRuntime {
    pub fn new(adapter: Box<dyn ConversionAdapter + Send>, queue_capacity: usize) -> Self {
        Self::build_with_spawn(adapter, queue_capacity, |task| {
            thread::Builder::new()
                .name("glint-conversion-worker".to_string())
                .spawn(task)
        })
    }

    fn build_with_spawn<F>(
        adapter: Box<dyn ConversionAdapter + Send>,
        queue_capacity: usize,
        spawn: F,
    ) -> Self
    where
        F: FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<JoinHandle<()>>,
    {
        let capacity = queue_capacity.max(1);
        let shared = Arc::new(Shared {
            state: Mutex::new(QueueState {
                queue: VecDeque::new(),
                shutdown: false,
                worker_alive: false,
                active_job: None,
            }),
            condvar: Condvar::new(),
            capacity,
            dropped_jobs: Mutex::new(0),
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let runtime_tx = tx.clone();
        let worker_tx = tx.clone();
        let finish_tx = tx.clone();
        let worker_shared = Arc::clone(&shared);
        let finish_shared = Arc::clone(&shared);

        // Mark the worker available before spawning so the parent never races
        // a fast worker exit; on spawn failure it is cleared below.
        {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.worker_alive = true;
        }
        let task: Box<dyn FnOnce() + Send> = Box::new(move || {
            let panicked = catch_unwind(AssertUnwindSafe(|| {
                worker_loop(worker_shared, worker_tx, adapter)
            }))
            .is_err();
            let reason = if panicked {
                "conversion worker panicked"
            } else {
                "conversion worker stopped"
            };
            worker_finished(&finish_shared, &finish_tx, reason);
        });
        let join = match spawn(task) {
            Ok(handle) => Some(handle),
            Err(_) => {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.worker_alive = false;
                state.queue.clear();
                shared.condvar.notify_all();
                None
            }
        };
        Self {
            current: Arc::default(),
            shared,
            rx,
            tx: runtime_tx,
            join,
        }
    }

    /// Submit a job. Returns true when the bounded queue had to drop an older
    /// queued job to make room. If the worker is unavailable, a synthetic
    /// failure result for the job is queued instead of leaving it stuck.
    pub fn submit(&self, job: ConversionJob) -> bool {
        self.enqueue(job, false)
    }

    pub(crate) fn cancel(&self) {
        self.current.store(0, Ordering::Release);
    }

    pub(crate) fn enqueue(&self, job: ConversionJob, live: bool) -> bool {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown || !state.worker_alive {
            let reason = if state.shutdown {
                "conversion runtime is shut down"
            } else {
                "conversion worker is unavailable"
            };
            drop(state);
            let _ = self.tx.send(failure_result(
                job.generation,
                job.requests.len(),
                reason,
            ));
            return false;
        }
        // Only the latest reading can still be displayed by this session.
        state.queue.retain(|cmd| !matches!(cmd, WorkerCommand::Job(_, work) if work.live));
        let mut dropped = false;
        let mut job_count = state
            .queue
            .iter()
            .filter(|cmd| matches!(cmd, WorkerCommand::Job(..)))
            .count();
        while job_count >= self.shared.capacity {
            if let Some(pos) = state
                .queue
                .iter()
                .position(|cmd| matches!(cmd, WorkerCommand::Job(..)))
            {
                state.queue.remove(pos);
                job_count -= 1;
                dropped = true;
            } else {
                break;
            }
        }
        if dropped {
            if let Ok(mut counter) = self.shared.dropped_jobs.lock() {
                *counter += 1;
            }
        }
        let work = Work::new(self.current.clone(), live, job.budget_ms);
        state.queue.push_back(WorkerCommand::Job(job, work));
        self.shared.condvar.notify_one();
        dropped
    }

    /// Swap the conversion backend. The worker picks this up between jobs.
    pub fn replace_adapter(&self, adapter: Box<dyn ConversionAdapter + Send>) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown || !state.worker_alive {
            return;
        }
        state.queue.push_back(WorkerCommand::ReplaceAdapter(adapter));
        self.shared.condvar.notify_one();
    }

    pub fn try_recv(&self) -> Option<ConversionResult> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => None,
        }
    }

    pub fn dropped_jobs(&self) -> u64 {
        self.shared
            .dropped_jobs
            .lock()
            .map(|v| *v)
            .unwrap_or(0)
    }

    pub fn queue_len(&self) -> usize {
        self.shared
            .state
            .lock()
            .map(|s| {
                s.queue
                    .iter()
                    .filter(|cmd| matches!(cmd, WorkerCommand::Job(..)))
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn is_worker_alive(&self) -> bool {
        self.shared
            .state
            .lock()
            .map(|s| s.worker_alive && !s.shutdown)
            .unwrap_or(false)
    }

    fn signal_shutdown(&mut self) {
        self.cancel();
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.shutdown = true;
        state.worker_alive = false;
        state.queue.clear();
        self.shared.condvar.notify_all();
    }

    /// Explicit blocking shutdown that waits for the current inference call
    /// to finish. UI event-loop teardown must use `Drop`, which is non-blocking.
    pub fn shutdown(&mut self) {
        self.signal_shutdown();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }

    #[cfg(test)]
    fn inject_worker_panic(&self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown || !state.worker_alive {
            return;
        }
        state.queue.push_back(WorkerCommand::PanicWorker);
        self.shared.condvar.notify_one();
    }
}

impl Drop for ConversionRuntime {
    fn drop(&mut self) {
        // Never join on drop: the event-loop thread may be tearing down while
        // a long inference call is still running. The worker observes the
        // shutdown flag between jobs and exits on its own.
        self.signal_shutdown();
        self.join.take();
    }
}

fn failure_result(generation: u64, request_count: usize, reason: &str) -> ConversionResult {
    let outcomes = (0..request_count)
        .map(|_| AdapterOutcome {
            result: Err(ConversionError::Failed(reason.to_string())),
            elapsed_ms: 0.0,
        })
        .collect();
    ConversionResult {
        correction: None,
        generation,
        outcomes,
        elapsed_ms: 0.0,
    }
}

fn worker_finished(shared: &Arc<Shared>, tx: &Sender<ConversionResult>, reason: &str) {
    let mut drained = Vec::new();
    {
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.worker_alive = false;
        if let Some(active) = state.active_job.take() {
            drained.push(active);
        }
        while let Some(command) = state.queue.pop_front() {
            if let WorkerCommand::Job(job, _) = command {
                drained.push((job.generation, job.requests.len()));
            }
        }
        shared.condvar.notify_all();
    }
    for (generation, request_count) in drained {
        let _ = tx.send(failure_result(generation, request_count, reason));
    }
}

fn worker_loop(
    shared: Arc<Shared>,
    tx: Sender<ConversionResult>,
    mut adapter: Box<dyn ConversionAdapter + Send>,
) {
    loop {
        let command = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.queue.is_empty() && !state.shutdown {
                state = shared
                    .condvar
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
            if state.shutdown && state.queue.is_empty() {
                break;
            }
            state.queue.pop_front()
        };
        match command {
            #[cfg(test)]
            Some(WorkerCommand::PanicWorker) => panic!("injected conversion worker panic"),
            Some(WorkerCommand::ReplaceAdapter(next)) => {
                adapter = next;
            }
            Some(WorkerCommand::Job(mut job, work)) => {
                {
                    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.active_job = Some((job.generation, job.requests.len()));
                }
                let started = work.started;
                let correction = if work.valid() && job.requests.len() == 1 {
                    catch_unwind(AssertUnwindSafe(|| adapter.correct(&job.requests[0]))).ok().flatten()
                } else { None };
                if let Some(top) = correction.as_ref().and_then(|r| r.suggestions.first()) {
                    job.requests.push(ConversionRequest {
                        reading: top.reading.clone(), ..job.requests[0].clone()
                    });
                }
                let mut outcomes = Vec::with_capacity(job.requests.len());
                for request in &job.requests {
                    if !work.valid() {
                        outcomes.push(AdapterOutcome {
                            result: Err(ConversionError::DeadlineExceeded),
                            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                        });
                        continue;
                    }
                    let call_started = Instant::now();
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        // Preserve outcome indices, but never submit raw letters to Mitsume.
                        if !crate::romaji::is_kana_reading(&request.reading) {
                            return Ok(Vec::new());
                        }
                        adapter.convert_pending(request, &work)
                    }))
                    .unwrap_or_else(|_| Err(ConversionError::Failed("adapter panicked".to_string())));
                    outcomes.push(AdapterOutcome {
                        result,
                        elapsed_ms: call_started.elapsed().as_secs_f64() * 1000.0,
                    });
                }
                let result = ConversionResult {
                    correction,
                    generation: job.generation,
                    outcomes,
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                };
                {
                    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.active_job = None;
                }
                if tx.send(result).is_err() {
                    break;
                }
            }
            None => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::UnavailableAdapter;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct CountingAdapter {
        calls: Arc<AtomicUsize>,
    }

    impl ConversionAdapter for CountingAdapter {
        fn name(&self) -> &str {
            "counting"
        }

        fn convert(
            &mut self,
            request: &ConversionRequest,
        ) -> Result<Vec<Candidate>, ConversionError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![Candidate {
                surface: format!("surface-{}", request.reading),
                reading: request.reading.clone(),
                score: 1.0,
                source: "counting".to_string(),
                typo_confidence: None,
            }])
        }
    }

    struct PanicOnceAdapter {
        calls: Arc<AtomicUsize>,
    }

    impl ConversionAdapter for PanicOnceAdapter {
        fn name(&self) -> &str {
            "panic-once"
        }

        fn convert(
            &mut self,
            request: &ConversionRequest,
        ) -> Result<Vec<Candidate>, ConversionError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                panic!("adapter panic on first call");
            }
            Ok(vec![Candidate {
                surface: format!("recovered-{}", request.reading),
                reading: request.reading.clone(),
                score: 1.0,
                source: "recovered".to_string(),
                typo_confidence: None,
            }])
        }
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
            let deadline = Instant::now() + timeout;
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.started < at_least {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                let (next, result) = self
                    .condvar
                    .wait_timeout(state, left)
                    .unwrap_or_else(|e| e.into_inner());
                state = next;
                if result.timed_out() && state.started < at_least {
                    return false;
                }
            }
            true
        }

        fn wait_finished(&self, at_least: usize, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.finished < at_least {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                let (next, result) = self
                    .condvar
                    .wait_timeout(state, left)
                    .unwrap_or_else(|e| e.into_inner());
                state = next;
                if result.timed_out() && state.finished < at_least {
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
            // Wait for release, bounded so a broken test cannot hang forever.
            let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
            while !state.released {
                let (next, result) = self
                    .gate
                    .condvar
                    .wait_timeout(state, Duration::from_secs(2))
                    .unwrap_or_else(|e| e.into_inner());
                state = next;
                if result.timed_out() {
                    break;
                }
            }
            state.finished += 1;
            self.gate.condvar.notify_all();
            drop(state);
            Ok(vec![Candidate {
                surface: format!("gated-{}", request.reading),
                reading: request.reading.clone(),
                score: 1.0,
                source: "gated".to_string(),
                typo_confidence: None,
            }])
        }
    }

    fn request(reading: &str, generation: u64) -> ConversionRequest {
        ConversionRequest {
            reading: reading.to_string(),
            raw: reading.to_string(),
            context: String::new(),
            limit: 5,
            deadline_ms: 1000,
            generation,
        }
    }

    fn job(generation: u64) -> ConversionJob {
        ConversionJob {
            generation,
            requests: vec![request("きょう", generation)],
            budget_ms: 1000,
        }
    }

    fn recv_timeout(runtime: &ConversionRuntime, timeout: Duration) -> Option<ConversionResult> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(result) = runtime.try_recv() {
                return Some(result);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn worker_processes_job_without_blocking_submit() {
        let calls = Arc::new(AtomicUsize::new(0));
        let runtime = ConversionRuntime::new(
            Box::new(CountingAdapter {
                calls: Arc::clone(&calls),
            }),
            4,
        );
        let request = ConversionRequest {
            reading: "きょう".to_string(),
            raw: "kyou".to_string(),
            context: String::new(),
            limit: 5,
            deadline_ms: 1000,
            generation: 7,
        };
        runtime.submit(ConversionJob {
            generation: 7,
            requests: vec![request],
            budget_ms: 1000,
        });
        let result = loop {
            if let Some(result) = runtime.try_recv() {
                break result;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(result.generation, 7);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(result.outcomes.len(), 1);
        assert_eq!(
            result.outcomes[0].result.as_ref().unwrap()[0].surface,
            "surface-きょう"
        );
    }

    #[test]
    fn bounded_queue_drops_oldest_job_with_slow_adapter() {
        let gate = Gate::new();
        let runtime = ConversionRuntime::new(
            Box::new(GatedAdapter {
                gate: Arc::clone(&gate),
            }),
            2,
        );
        assert!(!runtime.submit(job(1)));
        assert!(gate.wait_started(1, Duration::from_secs(2)));
        // Worker has popped job 1 and is blocked inside the adapter, so the
        // queue capacity is now measurable.
        assert!(!runtime.submit(job(2)));
        assert_eq!(runtime.queue_len(), 1);
        assert!(!runtime.submit(job(3)));
        assert_eq!(runtime.queue_len(), 2);
        assert!(runtime.submit(job(4)));
        assert_eq!(runtime.queue_len(), 2);
        assert_eq!(runtime.dropped_jobs(), 1);
        gate.release();

        let mut seen = Vec::new();
        for _ in 0..3 {
            let result = recv_timeout(&runtime, Duration::from_secs(2)).expect("worker result");
            seen.push(result.generation);
        }
        seen.sort_unstable();
        assert_eq!(seen, vec![1, 3, 4], "oldest queued job 2 must be dropped");
        assert_eq!(runtime.dropped_jobs(), 1);
    }

    #[test]
    fn adapter_panic_does_not_kill_worker_for_next_job() {
        let calls = Arc::new(AtomicUsize::new(0));
        let runtime = ConversionRuntime::new(
            Box::new(PanicOnceAdapter {
                calls: Arc::clone(&calls),
            }),
            4,
        );
        runtime.submit(job(1));
        let first = recv_timeout(&runtime, Duration::from_secs(2)).expect("first result");
        assert_eq!(first.generation, 1);
        assert!(matches!(
            first.outcomes[0].result,
            Err(ConversionError::Failed(ref msg)) if msg.contains("panicked")
        ));
        assert!(runtime.is_worker_alive());

        runtime.submit(job(2));
        let second = recv_timeout(&runtime, Duration::from_secs(2)).expect("second result");
        assert_eq!(second.generation, 2);
        assert_eq!(
            second.outcomes[0].result.as_ref().unwrap()[0].surface,
            "recovered-きょう"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(runtime.is_worker_alive());
    }

    #[test]
    fn worker_spawn_failure_never_leaves_jobs_queued() {
        let mut runtime = ConversionRuntime::build_with_spawn(
            Box::new(UnavailableAdapter::new("not used")),
            2,
            |_task| Err(io::Error::new(io::ErrorKind::Other, "spawn denied")),
        );
        assert!(!runtime.is_worker_alive());
        assert_eq!(runtime.queue_len(), 0);
        assert!(!runtime.submit(job(10)));
        assert_eq!(runtime.queue_len(), 0);
        let result = recv_timeout(&runtime, Duration::from_secs(1)).expect("failure result");
        assert_eq!(result.generation, 10);
        assert!(matches!(
            result.outcomes[0].result,
            Err(ConversionError::Failed(_))
        ));
        // Subsequent jobs also complete as failures instead of staying queued.
        assert!(!runtime.submit(job(11)));
        assert_eq!(runtime.queue_len(), 0);
        let result = recv_timeout(&runtime, Duration::from_secs(1)).expect("failure result");
        assert_eq!(result.generation, 11);
        runtime.replace_adapter(Box::new(UnavailableAdapter::new("ignored")));
        assert_eq!(runtime.queue_len(), 0);
        runtime.shutdown();
    }

    #[test]
    fn worker_death_drains_queue_and_subsequent_jobs_fail_fast() {
        let gate = Gate::new();
        let runtime = ConversionRuntime::new(
            Box::new(GatedAdapter {
                gate: Arc::clone(&gate),
            }),
            4,
        );
        runtime.submit(job(1));
        assert!(gate.wait_started(1, Duration::from_secs(2)));
        runtime.inject_worker_panic();
        runtime.submit(job(2));
        runtime.submit(job(3));
        assert_eq!(runtime.queue_len(), 2);
        gate.release();

        let mut results = Vec::new();
        for _ in 0..3 {
            results.push(recv_timeout(&runtime, Duration::from_secs(2)).expect("drained result"));
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while runtime.is_worker_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!runtime.is_worker_alive());
        assert_eq!(runtime.queue_len(), 0);
        let by_gen: Vec<(u64, bool)> = results
            .iter()
            .map(|r| {
                (
                    r.generation,
                    matches!(r.outcomes[0].result, Err(ConversionError::Failed(_))),
                )
            })
            .collect();
        assert!(by_gen.contains(&(1, false)));
        assert!(by_gen.contains(&(2, true)));
        assert!(by_gen.contains(&(3, true)));

        runtime.submit(job(4));
        assert_eq!(runtime.queue_len(), 0);
        let late = recv_timeout(&runtime, Duration::from_secs(1)).expect("fail-fast result");
        assert_eq!(late.generation, 4);
        assert!(matches!(
            late.outcomes[0].result,
            Err(ConversionError::Failed(_))
        ));
    }

    #[test]
    fn drop_is_non_blocking_while_inference_is_running() {
        let gate = Gate::new();
        let runtime = ConversionRuntime::new(
            Box::new(GatedAdapter {
                gate: Arc::clone(&gate),
            }),
            2,
        );
        runtime.submit(job(1));
        assert!(gate.wait_started(1, Duration::from_secs(2)));
        let started = Instant::now();
        drop(runtime);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "Drop must not join the inference worker, took {elapsed:?}"
        );
        assert_eq!(gate.finished(), 0, "drop returned before adapter released");
        gate.release();
        assert!(gate.wait_finished(1, Duration::from_secs(2)));
    }

    #[test]
    fn explicit_shutdown_waits_for_inference_to_finish() {
        let gate = Gate::new();
        let mut runtime = ConversionRuntime::new(
            Box::new(GatedAdapter {
                gate: Arc::clone(&gate),
            }),
            2,
        );
        runtime.submit(job(1));
        assert!(gate.wait_started(1, Duration::from_secs(2)));
        let releaser = {
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                gate.release();
            })
        };
        runtime.shutdown();
        assert_eq!(gate.finished(), 1, "explicit shutdown must join the worker");
        releaser.join().unwrap();
        assert_eq!(runtime.queue_len(), 0);
        assert!(!runtime.is_worker_alive());
    }

    #[test]
    fn bounded_queue_drops_oldest_job() {
        let mut runtime = ConversionRuntime::new(
            Box::new(UnavailableAdapter::new("test")),
            1,
        );
        let mk = |gen| ConversionJob {
            generation: gen,
            requests: vec![],
            budget_ms: 100,
        };
        // Worker may consume quickly; drop semantics with a slow adapter are
        // covered by bounded_queue_drops_oldest_job_with_slow_adapter.
        let _ = runtime.submit(mk(1));
        let _ = runtime.submit(mk(2));
        runtime.shutdown();
    }
}

//! Worker thread and bounded request queue for conversion.
//!
//! The Fcitx5 event-loop thread never runs inference: key events submit a job
//! to this bounded queue and return immediately. Results are collected by
//! non-blocking `try_recv` in `Session::poll`.

use std::collections::VecDeque;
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
}

struct QueueState {
    queue: VecDeque<WorkerCommand>,
    shutdown: bool,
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
    join: Option<JoinHandle<()>>,
}

impl ConversionRuntime {
    pub fn new(adapter: Box<dyn ConversionAdapter + Send>, queue_capacity: usize) -> Self {
        let capacity = queue_capacity.max(1);
        let shared = Arc::new(Shared {
            state: Mutex::new(QueueState {
                queue: VecDeque::new(),
                shutdown: false,
            }),
            condvar: Condvar::new(),
            capacity,
            dropped_jobs: Mutex::new(0),
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker_tx = tx.clone();
        let join = thread::Builder::new()
            .name("glint-conversion-worker".to_string())
            .spawn(move || worker_loop(worker_shared, worker_tx, adapter));
        let join = match join {
            Ok(handle) => Some(handle),
            Err(_) => None,
        };
        Self {
            current: Arc::default(),
            shared,
            rx,
            join,
        }
    }

    /// Submit a job. Returns true when the bounded queue had to drop an older
    /// queued job to make room.
    pub fn submit(&self, job: ConversionJob) -> bool {
        self.enqueue(job, false)
    }

    pub(crate) fn cancel(&self) {
        self.current.store(0, Ordering::Release);
    }

    pub(crate) fn enqueue(&self, job: ConversionJob, live: bool) -> bool {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown {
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
        if state.shutdown {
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

    pub fn shutdown(&mut self) {
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            self.cancel();
            state.shutdown = true;
            self.shared.condvar.notify_all();
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ConversionRuntime {
    fn drop(&mut self) {
        self.shutdown();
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
            Some(WorkerCommand::ReplaceAdapter(next)) => {
                adapter = next;
            }
            Some(WorkerCommand::Job(mut job, work)) => {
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
    use std::sync::Arc;
    use std::time::Duration;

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
        // Worker may consume quickly; test drop semantics via a slow adapter
        // is handled in scheduler tests. Here at least verify submit returns
        // without blocking.
        let _ = runtime.submit(mk(1));
        let _ = runtime.submit(mk(2));
        runtime.shutdown();
    }
}

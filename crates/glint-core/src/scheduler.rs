//! Monotonic generation, deadline, and bounded-queue scheduler.

use std::collections::VecDeque;

use crate::types::RejectReason;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobMeta {
    pub generation: u64,
    pub created_ms: u64,
    pub deadline_ms: u64,
}

#[derive(Clone, Debug)]
pub struct Scheduler {
    generation: u64,
    queue_capacity: usize,
    queue: VecDeque<JobMeta>,
    default_deadline_ms: u64,
    dropped_oldest: u64,
}

impl Scheduler {
    pub fn new(queue_capacity: usize, default_deadline_ms: u64) -> Self {
        Self {
            generation: 0,
            queue_capacity: queue_capacity.max(1),
            queue: VecDeque::new(),
            default_deadline_ms: default_deadline_ms.max(1),
            dropped_oldest: 0,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn set_deadline_ms(&mut self, deadline_ms: u64) {
        self.default_deadline_ms = deadline_ms.max(1);
    }

    /// Invalidate all in-flight work and return the new generation.
    pub fn invalidate(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Begin a conversion job: allocate the next generation, enqueue its
    /// metadata, and drop the oldest queued metadata when the bounded queue is
    /// full.
    pub fn begin(&mut self, now_ms: u64) -> JobMeta {
        self.generation = self.generation.wrapping_add(1);
        let meta = JobMeta {
            generation: self.generation,
            created_ms: now_ms,
            deadline_ms: now_ms.saturating_add(self.default_deadline_ms),
        };
        while self.queue.len() >= self.queue_capacity {
            self.queue.pop_front();
            self.dropped_oldest += 1;
        }
        self.queue.push_back(meta);
        meta
    }

    pub fn queue_len(&self) -> usize {
        self.queue.len()
    }

    pub fn dropped_oldest(&self) -> u64 {
        self.dropped_oldest
    }

    pub fn deadline_for(&self, generation: u64) -> Option<u64> {
        self.queue
            .iter()
            .find(|j| j.generation == generation)
            .map(|j| j.deadline_ms)
    }

    /// Check whether a completion for `generation` at `now_ms` may be applied.
    pub fn accept(&self, generation: u64, now_ms: u64) -> Result<JobMeta, RejectReason> {
        if generation != self.generation {
            return Err(RejectReason::Stale);
        }
        let Some(meta) = self.queue.iter().find(|j| j.generation == generation).copied() else {
            return Err(RejectReason::Unknown);
        };
        if now_ms > meta.deadline_ms {
            return Err(RejectReason::Expired);
        }
        Ok(meta)
    }

    /// Remove job metadata for a generation once its result was applied or
    /// abandoned (expired/fallback). Later arrivals become unknown/stale.
    pub fn finish(&mut self, generation: u64) {
        self.queue.retain(|j| j.generation != generation);
    }

    /// Drop expired queued jobs and report how many were removed.
    pub fn prune_expired(&mut self, now_ms: u64) -> usize {
        let before = self.queue.len();
        self.queue.retain(|j| now_ms <= j.deadline_ms);
        before - self.queue.len()
    }

    /// Returns the active job metadata if not expired.
    pub fn active_deadline(&self) -> Option<JobMeta> {
        self.queue
            .back()
            .copied()
            .filter(|j| j.generation == self.generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_and_expired_results_are_rejected() {
        let mut s = Scheduler::new(4, 250);
        let job1 = s.begin(1000);
        assert_eq!(s.accept(job1.generation, 1100).is_ok(), true);
        let job2 = s.begin(1200);
        assert_eq!(s.accept(job1.generation, 1210), Err(RejectReason::Stale));
        assert_eq!(s.accept(job2.generation, 1210).is_ok(), true);
        assert_eq!(s.accept(job2.generation, 1600), Err(RejectReason::Expired));
        s.finish(job2.generation);
        assert_eq!(s.accept(job2.generation, 1210), Err(RejectReason::Unknown));
    }

    #[test]
    fn bounded_queue_drops_oldest() {
        let mut s = Scheduler::new(2, 250);
        let a = s.begin(0);
        let b = s.begin(10);
        let c = s.begin(20);
        assert_eq!(s.queue_len(), 2);
        assert_eq!(s.dropped_oldest(), 1);
        assert_eq!(s.accept(a.generation, 25), Err(RejectReason::Stale));
        assert_eq!(s.accept(b.generation, 25), Err(RejectReason::Stale));
        assert_eq!(s.accept(c.generation, 25).is_ok(), true);
    }

    #[test]
    fn invalidate_marks_previous_generation_stale() {
        let mut s = Scheduler::new(4, 100);
        let job = s.begin(0);
        s.invalidate();
        assert_eq!(s.accept(job.generation, 10), Err(RejectReason::Stale));
    }

    #[test]
    fn prune_expired_removes_old_jobs() {
        let mut s = Scheduler::new(4, 10);
        s.begin(0);
        assert_eq!(s.prune_expired(20), 1);
        assert_eq!(s.queue_len(), 0);
    }
}

//! Phase progress and an estimate based on recent work in the current phase.

use std::{collections::VecDeque, time::Duration};
use web_time::Instant;

const WINDOW: Duration = Duration::from_secs(15);
const MIN_GAP: Duration = Duration::from_millis(100);
const MIN_SPAN: Duration = Duration::from_secs(1);

/// The export phase being reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Phase {
    /// Resolving the engine and checking the destination.
    Preflight,
    /// Producing frames.
    Render,
    /// Encoding media, possibly alongside rendering.
    Encode,
    /// Writing and committing the output.
    Write,
}

/// One progress update in the caller's work units.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Progress {
    /// Phase to which the counters and estimate belong.
    pub phase: Phase,
    /// Work units completed within this phase.
    pub completed: u64,
    /// Work units expected within this phase, if known.
    pub total: Option<u64>,
    /// Time remaining within this phase, if a rate is available.
    pub eta: Option<Duration>,
}

/// Estimates the remaining time of the current phase from a bounded trailing window.
///
/// Callers supply monotonic timestamps from the same clock. Rates reset when the phase
/// changes or the completed count goes backward.
#[derive(Default)]
pub struct ProgressTracker {
    last: Option<(Phase, u64)>,
    samples: VecDeque<(Instant, u64)>,
}

impl ProgressTracker {
    /// Observe the phase and return its progress. Before a workload size and a rate are
    /// available, ETA is unknown.
    pub fn observe(&mut self, now: Instant, phase: Phase, completed: u64, total: Option<u64>) -> Progress {
        let completed = total.map_or(completed, |total| completed.min(total));
        if self.last.is_some_and(|(last_phase, last_count)| phase != last_phase || completed < last_count) {
            self.samples.clear();
        }
        self.last = Some((phase, completed));
        self.sample(now, completed);
        let eta = total.and_then(|total| self.estimate(now, completed, total - completed));
        Progress { phase, completed, total, eta }
    }

    fn sample(&mut self, now: Instant, completed: u64) {
        if self.samples.back().is_some_and(|(time, _)| now.saturating_duration_since(*time) < MIN_GAP) {
            return;
        }
        if self.samples.len() == 1 && self.samples.front().is_some_and(|(_, count)| *count == completed) {
            self.samples.clear();
        }
        self.samples.push_back((now, completed));
        // Keep the newest baseline at or before the window boundary.
        while self.samples.get(1).is_some_and(|(time, _)| now.saturating_duration_since(*time) >= WINDOW) {
            self.samples.pop_front();
        }
    }

    fn estimate(&self, now: Instant, completed: u64, remaining: u64) -> Option<Duration> {
        if remaining == 0 {
            return Some(Duration::ZERO);
        }
        let &(start, before) = self.samples.front()?;
        let elapsed = now.saturating_duration_since(start);
        let work = completed - before;
        if elapsed < MIN_SPAN || work == 0 {
            return None;
        }
        Duration::try_from_secs_f64(elapsed.as_secs_f64() * remaining as f64 / work as f64).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::{Phase, ProgressTracker};
    use std::time::Duration;
    use web_time::Instant;

    #[test]
    fn rate_follows_the_phase_and_a_stall_increases_eta() {
        let mut tracker = ProgressTracker::default();
        let start = Instant::now();
        let busy = start + Duration::from_secs(2);
        let stalled = start + Duration::from_secs(3);
        assert_eq!(tracker.observe(start, Phase::Render, 0, Some(100)).eta, None);
        let active_eta = tracker.observe(busy, Phase::Render, 25, Some(100)).eta;
        assert!(active_eta.is_some());
        let stalled_eta = tracker.observe(stalled, Phase::Render, 25, Some(100)).eta;
        assert!(stalled_eta > active_eta);
        assert_eq!(tracker.observe(stalled, Phase::Encode, 25, Some(100)).eta, None);
        assert_eq!(tracker.observe(stalled, Phase::Encode, 100, Some(100)).eta, Some(Duration::ZERO));
    }
}

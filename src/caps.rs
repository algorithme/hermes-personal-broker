//! Hourly call caps, held in memory, that bound how much mail an agent can pull.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(3600);

/// At most `limit` calls in any sliding one-hour window.
pub struct HourlyCap {
    limit: usize,
    calls: Mutex<VecDeque<Instant>>,
}

impl HourlyCap {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            calls: Mutex::new(VecDeque::new()),
        }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Records a call at `now` and returns true, or returns false if the cap is reached.
    pub fn try_take(&self, now: Instant) -> bool {
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while calls
            .front()
            .is_some_and(|&t| now.duration_since(t) >= WINDOW)
        {
            calls.pop_front();
        }
        if calls.len() >= self.limit {
            return false;
        }
        calls.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_past_the_limit_until_the_window_slides() {
        let cap = HourlyCap::new(3);
        let t0 = Instant::now();
        assert!(cap.try_take(t0));
        assert!(cap.try_take(t0 + Duration::from_secs(10)));
        assert!(cap.try_take(t0 + Duration::from_secs(20)));
        assert!(!cap.try_take(t0 + Duration::from_secs(30)));
        assert!(!cap.try_take(t0 + Duration::from_secs(3599)));
        // The first call has aged out; one slot is free again, not three.
        assert!(cap.try_take(t0 + WINDOW));
        assert!(!cap.try_take(t0 + WINDOW + Duration::from_secs(1)));
    }
}

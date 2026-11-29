use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Sliding-window limiter per key (peer IP). Portal uses 20 requests / 10 s per IP.
pub struct RateLimiter {
    max: usize,
    window: Duration,
    hits: HashMap<String, Vec<Instant>>,
}

impl RateLimiter {
    pub fn new(max: usize, window: Duration) -> Self {
        Self { max, window, hits: HashMap::new() }
    }

    pub fn allow(&mut self, key: &str) -> bool {
        self.allow_at(key, Instant::now())
    }

    pub fn allow_at(&mut self, key: &str, now: Instant) -> bool {
        if self.hits.len() > 1000 {
            let window = self.window;
            self.hits.retain(|_, v| v.last().map_or(false, |t| now.duration_since(*t) < window));
        }
        let entry = self.hits.entry(key.to_string()).or_default();
        entry.retain(|t| now.duration_since(*t) < self.window);
        if entry.len() >= self.max {
            return false;
        }
        entry.push(now);
        true
    }
}

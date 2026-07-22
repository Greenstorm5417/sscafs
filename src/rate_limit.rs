use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct RateLimiter {
    buckets: Mutex<HashMap<String, TokenBucket>>,
}

struct TokenBucket {
    tokens: f64,
    last: Instant,
    capacity: f64,
    refill_per_sec: f64,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(&self, key: &str, capacity: f64, refill_per_sec: f64) -> bool {
        let mut map = self.buckets.lock().unwrap();
        let now = Instant::now();
        let bucket = map.entry(key.to_string()).or_insert(TokenBucket {
            tokens: capacity,
            last: now,
            capacity,
            refill_per_sec,
        });
        bucket.capacity = capacity;
        bucket.refill_per_sec = refill_per_sec;
        let elapsed = now.duration_since(bucket.last).as_secs_f64();
        bucket.last = now;
        bucket.tokens = (bucket.tokens + elapsed * refill_per_sec).min(capacity);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    pub fn check_window(&self, key: &str, max_events: u32, window: Duration) -> bool {
        let capacity = max_events as f64;
        let refill = if window.as_secs_f64() > 0.0 {
            capacity / window.as_secs_f64()
        } else {
            capacity
        };
        self.check(key, capacity, refill)
    }
}

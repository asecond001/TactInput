use std::time::Instant;

/// Lightweight per-connection token bucket rate limiter.
///
/// When `burst == 0`, rate limiting is disabled and every message is permitted.
#[derive(Debug)]
pub struct TokenBucket {
    enabled: bool,
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl TokenBucket {
    /// Create a new token bucket starting full at `burst` tokens.
    pub fn new(refill_per_sec: u32, burst: u32) -> Self {
        Self::new_at(refill_per_sec, burst, Instant::now())
    }

    pub fn new_at(refill_per_sec: u32, burst: u32, now: Instant) -> Self {
        let cap = f64::from(burst);
        Self {
            enabled: burst > 0,
            capacity: cap,
            tokens: cap,
            refill_per_sec: f64::from(refill_per_sec),
            last_refill: now,
        }
    }

    /// Consume one token at the current instant; returns `false` if rate limit is exceeded.
    pub fn allow(&mut self) -> bool {
        self.allow_at(Instant::now())
    }

    /// Deterministic variant of [`Self::allow`] accepting an explicit timestamp.
    pub fn allow_at(&mut self, now: Instant) -> bool {
        if !self.enabled {
            return true;
        }
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn enforces_burst_and_refills_over_time() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new_at(2, 3, start);

        assert!(bucket.allow_at(start));
        assert!(bucket.allow_at(start));
        assert!(bucket.allow_at(start));
        assert!(!bucket.allow_at(start));

        // After 500ms at 2/sec -> 1 token refilled.
        let t1 = start + Duration::from_millis(500);
        assert!(bucket.allow_at(t1));
        assert!(!bucket.allow_at(t1));

        // After 5 seconds, tokens cap at burst=3.
        let t2 = t1 + Duration::from_secs(5);
        assert!(bucket.allow_at(t2));
        assert!(bucket.allow_at(t2));
        assert!(bucket.allow_at(t2));
        assert!(!bucket.allow_at(t2));
    }

    #[test]
    fn zero_burst_disables_limiting() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new_at(0, 0, start);
        for _ in 0..1_000 {
            assert!(bucket.allow_at(start));
        }
    }
}

//! Per-process request limit of the gateway (ADR 0014, `ResourceExhausted`).
//!
//! A token bucket shared by all requests that pass the guard (REST and MCP over HTTP alike):
//! `burst` requests at once, refilled at `per_second`. The health route is exempt. No clock
//! per client and no state on disk; the limit protects the machine from a runaway local
//! client, not from an attacker (who would need the token anyway).

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use crate::dto::ApiError;

/// Default sustained rate (requests per second).
pub const DEFAULT_PER_SECOND: u32 = 20;
/// Default burst size (requests).
pub const DEFAULT_BURST: u32 = 40;

/// Configuration of the limit. Both values are at least 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    per_second: u32,
    burst: u32,
}

impl RateLimit {
    pub fn new(per_second: u32, burst: u32) -> Result<Self, ApiError> {
        if per_second == 0 || burst == 0 {
            return Err(ApiError::invalid(
                "invalid_rate_limit",
                "rate and burst must be at least 1",
            ));
        }
        Ok(Self { per_second, burst })
    }

    pub fn per_second(&self) -> u32 {
        self.per_second
    }

    pub fn burst(&self) -> u32 {
        self.burst
    }
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            per_second: DEFAULT_PER_SECOND,
            burst: DEFAULT_BURST,
        }
    }
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

/// The token bucket.
pub struct Limiter {
    config: RateLimit,
    bucket: Mutex<Bucket>,
}

impl Limiter {
    pub fn new(config: RateLimit) -> Self {
        Self {
            config,
            bucket: Mutex::new(Bucket {
                tokens: f64::from(config.burst),
                last: Instant::now(),
            }),
        }
    }

    /// Takes one request from the bucket, or returns how long to wait for the next one.
    pub fn check(&self) -> Result<(), Duration> {
        self.check_at(Instant::now())
    }

    pub(crate) fn check_at(&self, now: Instant) -> Result<(), Duration> {
        let rate = f64::from(self.config.per_second);
        let mut b = self.bucket.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed = now.saturating_duration_since(b.last).as_secs_f64();
        b.tokens = (b.tokens + elapsed * rate).min(f64::from(self.config.burst));
        b.last = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - b.tokens) / rate))
        }
    }
}

/// The error of a refused request and the `Retry-After` value (whole seconds, at least 1).
pub fn refusal(wait: Duration) -> (ApiError, u64) {
    (
        ApiError::exhausted("rate_limited", "too many requests, retry later"),
        wait.as_secs_f64().ceil().max(1.0) as u64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_then_refusal_then_recovery() {
        let l = Limiter::new(RateLimit::new(10, 3).unwrap());
        let t0 = Instant::now();
        for _ in 0..3 {
            l.check_at(t0).unwrap();
        }
        let wait = l.check_at(t0).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= Duration::from_millis(100));
        assert!(l.check_at(t0 + Duration::from_millis(50)).is_err());
        l.check_at(t0 + Duration::from_millis(110)).unwrap();
        // The bucket never holds more than the burst.
        let later = t0 + Duration::from_secs(60);
        for _ in 0..3 {
            l.check_at(later).unwrap();
        }
        assert!(l.check_at(later).is_err());
    }

    #[test]
    fn zero_values_are_refused() {
        assert!(RateLimit::new(0, 1).is_err());
        assert!(RateLimit::new(1, 0).is_err());
        assert_eq!(RateLimit::default().per_second(), 20);
        assert_eq!(RateLimit::default().burst(), 40);
    }

    #[test]
    fn retry_after_is_whole_seconds_and_at_least_one() {
        assert_eq!(refusal(Duration::from_millis(10)).1, 1);
        assert_eq!(refusal(Duration::from_millis(1500)).1, 2);
    }
}

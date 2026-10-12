//! Reconnect backoff with jitter and a hard stop (no infinite loops).

use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BackoffPolicy {
    pub base_ms: u64,
    pub cap_ms: u64,
    /// Give up after this many consecutive failed attempts…
    pub max_attempts: u32,
    /// …or after this much time since the first failure, whichever comes first.
    pub max_elapsed_ms: u64,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            base_ms: 500,
            cap_ms: 30_000,
            max_attempts: 12,
            max_elapsed_ms: 5 * 60_000,
        }
    }
}

/// "Equal jitter" exponential backoff: delay ∈ [c/2, c], c = min(cap, base·2ⁿ).
/// Never returns near-zero delays (avoids hammering) and spreads clients
/// apart after a server restart (avoids synchronized reconnect storms).
#[derive(Debug, Clone)]
pub struct Backoff {
    policy: BackoffPolicy,
    attempt: u32,
    elapsed_ms: u64,
}

impl Backoff {
    pub fn new(policy: BackoffPolicy) -> Self {
        Self {
            policy,
            attempt: 0,
            elapsed_ms: 0,
        }
    }

    /// Upper bound of the n-th delay (for tests and UIs).
    pub fn ceiling_ms(policy: &BackoffPolicy, attempt: u32) -> u64 {
        let exp = policy.base_ms.saturating_mul(1u64 << attempt.min(30));
        exp.min(policy.cap_ms)
    }

    /// Delay before the next attempt, or `None` to give up. `rand01` ∈ [0, 1)
    /// is supplied by the caller (testable, no RNG dependency).
    /// `retry_after_ms` from the server is honoured as a lower bound.
    pub fn next_delay(&mut self, rand01: f64, retry_after_ms: Option<u64>) -> Option<Duration> {
        if self.attempt >= self.policy.max_attempts || self.elapsed_ms >= self.policy.max_elapsed_ms
        {
            return None;
        }
        let c = Self::ceiling_ms(&self.policy, self.attempt);
        let r = rand01.clamp(0.0, 1.0);
        let mut d = c / 2 + ((c - c / 2) as f64 * r) as u64;
        if let Some(ra) = retry_after_ms {
            d = d.max(ra.min(24 * 3600 * 1000));
        }
        self.attempt += 1;
        self.elapsed_ms = self.elapsed_ms.saturating_add(d);
        Some(Duration::from_millis(d))
    }

    pub fn attempts(&self) -> u32 {
        self.attempt
    }

    /// After a success or a network change: start over.
    pub fn reset(&mut self) {
        self.attempt = 0;
        self.elapsed_ms = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_grow_within_bounds_and_stop() {
        let p = BackoffPolicy::default();
        let mut b = Backoff::new(p);
        let mut last_ceiling = 0;
        for n in 0..p.max_attempts {
            let c = Backoff::ceiling_ms(&p, n);
            assert!(c >= last_ceiling && c <= p.cap_ms);
            last_ceiling = c;
            let lo = b.clone().next_delay(0.0, None).unwrap().as_millis() as u64;
            let d = b.next_delay(0.999, None).unwrap().as_millis() as u64;
            assert!(
                lo >= c / 2 && d <= c,
                "attempt {n}: {lo}..{d} not within [{}, {c}]",
                c / 2
            );
        }
        assert_eq!(b.next_delay(0.5, None), None, "gives up after max_attempts");
        b.reset();
        assert!(b.next_delay(0.5, None).is_some());
    }

    #[test]
    fn retry_after_is_respected_and_time_budget_applies() {
        let p = BackoffPolicy {
            max_elapsed_ms: 10_000,
            ..Default::default()
        };
        let mut b = Backoff::new(p);
        assert_eq!(
            b.next_delay(0.0, Some(9_000)),
            Some(Duration::from_millis(9_000))
        );
        assert!(b.next_delay(0.0, Some(2_000)).is_some());
        assert_eq!(b.next_delay(0.0, None), None, "time budget exhausted");
    }
}

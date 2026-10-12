//! Candidate scoring (docs/NETWORK_ADAPTATION.md §3).
//!
//! A candidate is (server, transport). Its score combines measured
//! availability, latency (median and tail), loss and stability, plus a small
//! preference for stable transports. Unknown candidates get neutral priors so
//! they are explored, but measured data quickly dominates — the choice is
//! never just "whatever worked last".

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::failure::{FailureKind, Scope};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CandidateKey {
    pub server_id: String,
    /// "wireguard" | "avp-quic" | "avp-tls"
    pub transport: String,
}

impl CandidateKey {
    pub fn new(server: &str, transport: &str) -> Self {
        Self {
            server_id: server.into(),
            transport: transport.into(),
        }
    }

    pub fn is_experimental(&self) -> bool {
        self.transport != "wireguard"
    }

    pub fn is_udp(&self) -> bool {
        self.transport != "avp-tls"
    }
}

const RTT_WINDOW: usize = 32;
const EWMA_ALPHA: f64 = 0.3;
const PRIOR_AVAILABILITY: f64 = 0.6;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CandidateStats {
    pub attempts: u32,
    pub successes: u32,
    /// EWMA of attempt outcomes (1 = success). `None` until the first attempt.
    pub availability: Option<f64>,
    pub rtt_ms: VecDeque<f64>,
    /// EWMA of measured loss ratio (0..1).
    pub loss: Option<f64>,
    pub consecutive_failures: u32,
    pub last_failure: Option<FailureKind>,
    /// Unexpected session losses and total connected time (stability).
    pub drops: u32,
    pub connected_secs: f64,
    /// Circuit breaker: not eligible before this time (ms, caller's clock).
    pub blocked_until_ms: Option<u64>,
    /// Not eligible until the profile changes or the user retries manually.
    pub blocked_permanently: bool,
}

impl CandidateStats {
    pub fn record_success(&mut self, rtt_ms: Option<f64>) {
        self.attempts += 1;
        self.successes += 1;
        self.consecutive_failures = 0;
        self.blocked_until_ms = None;
        self.availability = Some(ewma(self.availability, 1.0));
        if let Some(r) = rtt_ms {
            self.add_rtt(r);
        }
    }

    pub fn record_failure(&mut self, kind: FailureKind, now_ms: u64, block_ms: u64) {
        self.attempts += 1;
        self.consecutive_failures += 1;
        self.last_failure = Some(kind);
        self.availability = Some(ewma(self.availability, 0.0));
        if kind.is_permanent() {
            self.blocked_permanently = true;
        } else {
            self.blocked_until_ms = Some(now_ms + block_ms);
        }
    }

    pub fn add_rtt(&mut self, rtt_ms: f64) {
        if rtt_ms.is_finite() && rtt_ms >= 0.0 {
            if self.rtt_ms.len() == RTT_WINDOW {
                self.rtt_ms.pop_front();
            }
            self.rtt_ms.push_back(rtt_ms);
        }
    }

    pub fn add_loss(&mut self, loss_ratio: f64) {
        self.loss = Some(ewma(self.loss, loss_ratio.clamp(0.0, 1.0)));
    }

    pub fn record_session_end(&mut self, connected_secs: f64, unexpected: bool) {
        self.connected_secs += connected_secs.max(0.0);
        if unexpected {
            self.drops += 1;
        }
    }

    pub fn percentile(&self, p: f64) -> Option<f64> {
        if self.rtt_ms.is_empty() {
            return None;
        }
        let mut v: Vec<f64> = self.rtt_ms.iter().copied().collect();
        v.sort_by(|a, b| a.total_cmp(b));
        let idx = ((p / 100.0) * (v.len() - 1) as f64).round() as usize;
        Some(v[idx.min(v.len() - 1)])
    }

    /// Network changed: path blocks may no longer apply.
    pub fn clear_path_blocks(&mut self) {
        if self
            .last_failure
            .map(|k| k.scope() == Scope::Path)
            .unwrap_or(true)
        {
            self.blocked_until_ms = None;
            self.consecutive_failures = 0;
        }
    }

    pub fn eligible(&self, now_ms: u64) -> bool {
        !self.blocked_permanently && self.blocked_until_ms.is_none_or(|t| now_ms >= t)
    }
}

fn ewma(prev: Option<f64>, x: f64) -> f64 {
    match prev {
        None => x,
        Some(p) => p + EWMA_ALPHA * (x - p),
    }
}

/// User preferences that affect scoring.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Preferences {
    /// Preferred server id (user's choice in the server list).
    pub preferred_server: Option<String>,
    /// Preferred transport ("automatic" when `None`).
    pub preferred_transport: Option<String>,
}

/// Score in [0, 100]. Higher is better.
pub fn score(key: &CandidateKey, s: &CandidateStats, prefs: &Preferences) -> f64 {
    let availability = s.availability.unwrap_or(PRIOR_AVAILABILITY);
    let mut total = 45.0 * availability;
    total += match s.percentile(50.0) {
        Some(p50) => 20.0 * (1.0 - (p50 / 500.0).min(1.0)),
        None => 10.0,
    };
    total += match (s.percentile(50.0), s.percentile(95.0)) {
        (Some(p50), Some(p95)) => 10.0 * (1.0 - ((p95 - p50) / 300.0).clamp(0.0, 1.0)),
        _ => 5.0,
    };
    total += match s.loss {
        Some(l) => 10.0 * (1.0 - (l * 10.0).min(1.0)),
        None => 5.0,
    };
    total += if s.connected_secs > 0.0 || s.drops > 0 {
        let hours = (s.connected_secs / 3600.0).max(0.25);
        10.0 * (1.0 - (f64::from(s.drops) / hours / 6.0).min(1.0))
    } else {
        7.0
    };
    // Stable transport preferred unless the user chose otherwise.
    total += if key.is_experimental() { 0.0 } else { 3.0 };
    if prefs.preferred_transport.as_deref() == Some(key.transport.as_str()) {
        total += 15.0;
    }
    if prefs.preferred_server.as_deref() == Some(key.server_id.as_str()) {
        total += 12.0;
    }
    total.clamp(0.0, 100.0)
}

/// Eligible candidates, best first. Ties are broken by key for determinism.
pub fn rank<'a>(
    candidates: impl IntoIterator<Item = (&'a CandidateKey, &'a CandidateStats)>,
    prefs: &Preferences,
    now_ms: u64,
) -> Vec<(CandidateKey, f64)> {
    let mut v: Vec<(CandidateKey, f64)> = candidates
        .into_iter()
        .filter(|(_, s)| s.eligible(now_ms))
        .map(|(k, s)| (k.clone(), score(k, s, prefs)))
        .collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_quality_beats_last_success() {
        // A: worked last time but slow and lossy. B: consistently good.
        let a = CandidateKey::new("s1", "wireguard");
        let b = CandidateKey::new("s1", "avp-quic");
        let mut sa = CandidateStats::default();
        for _ in 0..5 {
            sa.add_rtt(420.0);
        }
        sa.add_loss(0.08);
        sa.record_failure(FailureKind::Timeout, 0, 0);
        sa.record_success(Some(400.0));
        let mut sb = CandidateStats::default();
        for _ in 0..5 {
            sb.record_success(Some(40.0));
        }
        sb.add_loss(0.0);
        let r = rank([(&a, &sa), (&b, &sb)], &Preferences::default(), 1);
        assert_eq!(r[0].0, b);
    }

    #[test]
    fn blocked_candidates_are_excluded_until_expiry() {
        let k = CandidateKey::new("s1", "wireguard");
        let mut s = CandidateStats::default();
        s.record_failure(FailureKind::Timeout, 1_000, 5_000);
        assert!(rank([(&k, &s)], &Preferences::default(), 2_000).is_empty());
        assert_eq!(rank([(&k, &s)], &Preferences::default(), 6_000).len(), 1);
        s.record_failure(FailureKind::Revoked, 6_000, 0);
        assert!(rank([(&k, &s)], &Preferences::default(), 99_999_999).is_empty());
    }

    #[test]
    fn preferences_shift_choice() {
        let a = CandidateKey::new("s1", "wireguard");
        let b = CandidateKey::new("s2", "wireguard");
        let s = CandidateStats::default();
        let prefs = Preferences {
            preferred_server: Some("s2".into()),
            preferred_transport: None,
        };
        assert_eq!(rank([(&a, &s), (&b, &s)], &prefs, 0)[0].0, b);
    }

    #[test]
    fn percentiles() {
        let mut s = CandidateStats::default();
        for v in 1..=100 {
            s.add_rtt(v as f64);
        }
        // Window keeps the last 32 samples: 69..=100.
        assert_eq!(s.percentile(50.0), Some(85.0));
        assert_eq!(s.percentile(95.0), Some(98.0));
    }
}

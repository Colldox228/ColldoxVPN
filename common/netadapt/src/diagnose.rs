//! Network diagnosis: turns probe results into a verdict a person can act on
//! (docs/NETWORK_ADAPTATION.md §4). Never promises that a network can be made
//! to work: it reports what is reachable and what is not.

use serde::{Deserialize, Serialize};

use crate::failure::FailureKind;
use crate::score::CandidateKey;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ProbeOutcome {
    Ok {
        rtt_ms: f64,
    },
    Failed {
        kind: FailureKind,
    },
    /// Present in the profile but not allowed by the administrator's policy.
    NotAllowed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub key: CandidateKey,
    #[serde(flatten)]
    pub outcome: ProbeOutcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeReport {
    /// The OS reports a working (validated) internet connection.
    pub network_available: bool,
    /// For servers given by host name: whether resolution worked.
    #[serde(default)]
    pub dns_failed_servers: Vec<String>,
    pub probes: Vec<ProbeResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Every allowed transport works.
    Ok,
    NoNetwork,
    DnsFailure,
    /// Some transports work, others are blocked on this network.
    PartiallyBlocked,
    /// UDP to the server is blocked; TCP works.
    UdpBlocked,
    /// Connections are cut during setup (filtering of the handshake).
    HandshakeInterrupted,
    /// Internet works, but no transport reaches any server.
    ServerUnreachable,
    /// Allowed transports are blocked; transports the policy forbids were not tried.
    PolicyRestricted,
    ServerBusy,
    ServerIdentityMismatch,
    AccessRevoked,
    /// The server refused the device because its subscription is not active.
    SubscriptionInactive,
    NotRegistered,
    Incompatible,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Diagnosis {
    pub verdict: Verdict,
    pub working: Vec<CandidateKey>,
    pub blocked: Vec<(CandidateKey, FailureKind)>,
    pub not_allowed: Vec<CandidateKey>,
    /// Best working candidate (lowest RTT, stable transport on ties).
    pub recommendation: Option<CandidateKey>,
}

/// Penalty (ms) added to the RTT of experimental transports when ranking.
pub const EXPERIMENTAL_PENALTY_MS: f64 = 15.0;
/// Penalty (ms) for TCP-based transports (TCP-over-TCP behaves worse under loss).
pub const TCP_PENALTY_MS: f64 = 15.0;

fn effective_rtt(k: &CandidateKey, rtt: f64) -> f64 {
    rtt + if k.is_experimental() {
        EXPERIMENTAL_PENALTY_MS
    } else {
        0.0
    } + if k.is_udp() { 0.0 } else { TCP_PENALTY_MS }
}

pub fn diagnose(r: &ProbeReport) -> Diagnosis {
    let mut working: Vec<(CandidateKey, f64)> = Vec::new();
    let mut blocked = Vec::new();
    let mut not_allowed = Vec::new();
    for p in &r.probes {
        match &p.outcome {
            ProbeOutcome::Ok { rtt_ms } => working.push((p.key.clone(), *rtt_ms)),
            ProbeOutcome::Failed { kind } => blocked.push((p.key.clone(), *kind)),
            ProbeOutcome::NotAllowed => not_allowed.push(p.key.clone()),
        }
    }
    // Rank by RTT plus a penalty for experimental and TCP-based transports,
    // so the stable transport wins unless the others are clearly better.
    working.sort_by(|a, b| {
        effective_rtt(&a.0, a.1)
            .total_cmp(&effective_rtt(&b.0, b.1))
            .then_with(|| a.0.is_experimental().cmp(&b.0.is_experimental()))
            .then_with(|| a.0.cmp(&b.0))
    });
    let recommendation = working.first().map(|w| w.0.clone());
    let any = |k: FailureKind| blocked.iter().any(|(_, f)| *f == k);
    let all_blocked_are = |pred: &dyn Fn(FailureKind) -> bool| {
        !blocked.is_empty() && blocked.iter().all(|(_, f)| pred(*f))
    };

    let verdict = if !r.network_available {
        Verdict::NoNetwork
    } else if any(FailureKind::PinMismatch) {
        // Security-relevant: always surfaced, even if something else works.
        Verdict::ServerIdentityMismatch
    } else if any(FailureKind::Revoked) {
        Verdict::AccessRevoked
    } else if any(FailureKind::SubscriptionInactive) {
        // Account-wide: no other server or transport will accept the device.
        Verdict::SubscriptionInactive
    } else if working.is_empty() && any(FailureKind::AuthFailed) {
        Verdict::NotRegistered
    } else if working.is_empty() && any(FailureKind::Incompatible) {
        Verdict::Incompatible
    } else if !working.is_empty() {
        let udp_failed: Vec<_> = blocked.iter().filter(|(k, _)| k.is_udp()).collect();
        let tcp_ok = working.iter().any(|(k, _)| !k.is_udp());
        let udp_ok = working.iter().any(|(k, _)| k.is_udp());
        if blocked.is_empty() {
            Verdict::Ok
        } else if tcp_ok
            && !udp_ok
            && !udp_failed.is_empty()
            // Silent drops (timeout) or ICMP rejections (refused) both mean "blocked".
            && udp_failed
                .iter()
                .all(|(_, f)| matches!(f, FailureKind::Timeout | FailureKind::Refused))
        {
            Verdict::UdpBlocked
        } else {
            Verdict::PartiallyBlocked
        }
    } else if r
        .probes
        .iter()
        .all(|p| p.outcome == ProbeOutcome::NotAllowed)
        && !r.probes.is_empty()
    {
        Verdict::PolicyRestricted
    } else if !r.dns_failed_servers.is_empty()
        && all_blocked_are(&|f| matches!(f, FailureKind::DnsFailure | FailureKind::Timeout))
    {
        Verdict::DnsFailure
    } else if all_blocked_are(&|f| {
        matches!(
            f,
            FailureKind::RateLimited | FailureKind::ServerFull | FailureKind::ServerShutdown
        )
    }) {
        Verdict::ServerBusy
    } else if any(FailureKind::Interrupted) {
        Verdict::HandshakeInterrupted
    } else if !not_allowed.is_empty() {
        Verdict::PolicyRestricted
    } else {
        Verdict::ServerUnreachable
    };
    Diagnosis {
        verdict,
        working: working.into_iter().map(|w| w.0).collect(),
        blocked,
        not_allowed,
        recommendation,
    }
}

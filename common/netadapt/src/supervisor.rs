//! Reconnect supervisor (docs/NETWORK_ADAPTATION.md §5).
//!
//! Deterministic state machine: the caller feeds events (with its own clock
//! and random numbers) and executes the returned [`Action`]. Guarantees:
//!
//! * fast failover — if another eligible candidate exists, it is tried at once;
//! * after every candidate failed in a round, wait with jittered backoff;
//! * bounded effort — after the backoff budget is exhausted, stop and report
//!   (no infinite reconnect loops); a network change starts a fresh budget;
//! * permanent failures (revoked, identity mismatch, incompatible) stop
//!   immediately instead of retrying.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::backoff::{Backoff, BackoffPolicy};
use crate::failure::{FailureKind, Scope};
use crate::score::{rank, CandidateKey, CandidateStats, Preferences};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// User asked to connect (or always-on VPN started).
    Start,
    /// User asked to disconnect.
    Stop,
    Connected {
        key: CandidateKey,
        rtt_ms: Option<f64>,
    },
    ConnectFailed {
        key: CandidateKey,
        kind: FailureKind,
        retry_after_ms: Option<u64>,
    },
    /// An established session ended. `kind = None` means a deliberate local close.
    SessionEnded {
        key: CandidateKey,
        kind: Option<FailureKind>,
        connected_secs: f64,
    },
    NetworkChanged {
        available: bool,
    },
    Measurement {
        key: CandidateKey,
        rtt_ms: Option<f64>,
        loss: Option<f64>,
    },
    /// The delay from a previous `Wait` elapsed.
    Tick,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Connect {
        key: CandidateKey,
    },
    Wait {
        ms: u64,
    },
    /// Nothing to do (keep current session / stay idle).
    Stay,
    /// Device is offline; wait for `NetworkChanged { available: true }`.
    WaitForNetwork,
    Stop {
        reason: StopReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StopReason {
    UserRequested,
    /// Retry budget exhausted. Resumes automatically on a network change.
    GaveUp {
        last: Option<FailureKind>,
    },
    /// Retrying cannot help (revoked, identity mismatch, …).
    Permanent {
        kind: FailureKind,
    },
    /// No candidate is usable (all blocked permanently or none configured).
    NoCandidates {
        last: Option<FailureKind>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Idle,
    Connecting(CandidateKey),
    Connected(CandidateKey),
    Waiting,
    Offline,
    Stopped,
}

/// Loss level that triggers a proactive switch while connected.
const SWITCH_LOSS: f64 = 0.25;
const SWITCH_MIN_MEASUREMENTS: u32 = 5;

pub struct Supervisor {
    candidates: BTreeMap<CandidateKey, CandidateStats>,
    prefs: Preferences,
    /// When set, only candidates with this transport are used (manual mode).
    manual_transport: Option<String>,
    policy: BackoffPolicy,
    backoff: Backoff,
    state: State,
    tried_this_round: BTreeSet<CandidateKey>,
    last_failure: Option<FailureKind>,
    gave_up: bool,
    measurements_since_connect: u32,
}

impl Supervisor {
    pub fn new(
        candidates: Vec<CandidateKey>,
        policy: BackoffPolicy,
        prefs: Preferences,
        manual_transport: Option<String>,
    ) -> Self {
        Self {
            candidates: candidates
                .into_iter()
                .map(|k| (k, CandidateStats::default()))
                .collect(),
            prefs,
            manual_transport,
            policy,
            backoff: Backoff::new(policy),
            state: State::Idle,
            tried_this_round: BTreeSet::new(),
            last_failure: None,
            gave_up: false,
            measurements_since_connect: 0,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn stats(&self, key: &CandidateKey) -> Option<&CandidateStats> {
        self.candidates.get(key)
    }

    pub fn ranking(&self, now_ms: u64) -> Vec<(CandidateKey, f64)> {
        rank(self.usable(), &self.prefs, now_ms)
    }

    fn usable(&self) -> impl Iterator<Item = (&CandidateKey, &CandidateStats)> {
        let manual = self.manual_transport.clone();
        self.candidates
            .iter()
            .filter(move |(k, _)| manual.as_ref().is_none_or(|t| &k.transport == t))
    }

    fn block_server(&mut self, server: &str, kind: FailureKind, now_ms: u64, block_ms: u64) {
        for (k, s) in self.candidates.iter_mut() {
            if k.server_id == server {
                s.last_failure = Some(kind);
                if kind.is_permanent() {
                    s.blocked_permanently = true;
                } else {
                    s.blocked_until_ms =
                        Some(s.blocked_until_ms.unwrap_or(0).max(now_ms + block_ms));
                }
            }
        }
    }

    /// Chooses what to do next when not connected.
    fn next_attempt(&mut self, now_ms: u64, rand01: f64, retry_after_ms: Option<u64>) -> Action {
        let ranked = rank(self.usable(), &self.prefs, now_ms);
        if let Some((k, _)) = ranked
            .iter()
            .find(|(k, _)| !self.tried_this_round.contains(k))
        {
            let k = k.clone();
            self.tried_this_round.insert(k.clone());
            self.state = State::Connecting(k.clone());
            return Action::Connect { key: k };
        }
        // Everything eligible was tried (or nothing is eligible right now).
        let any_left = self.usable().any(|(_, s)| !s.blocked_permanently);
        if !any_left {
            self.state = State::Stopped;
            return Action::Stop {
                reason: StopReason::NoCandidates {
                    last: self.last_failure,
                },
            };
        }
        self.tried_this_round.clear();
        // Wait at least until the earliest temporary block expires.
        let earliest = self
            .usable()
            .filter(|(_, s)| !s.blocked_permanently)
            .filter_map(|(_, s)| s.blocked_until_ms)
            .map(|t| t.saturating_sub(now_ms))
            .min();
        let ranked_now = !ranked.is_empty();
        let floor = if ranked_now {
            retry_after_ms
        } else {
            earliest.max(retry_after_ms)
        };
        match self.backoff.next_delay(rand01, floor) {
            Some(d) => {
                self.state = State::Waiting;
                Action::Wait {
                    ms: d.as_millis() as u64,
                }
            }
            None => {
                self.state = State::Stopped;
                self.gave_up = true;
                Action::Stop {
                    reason: StopReason::GaveUp {
                        last: self.last_failure,
                    },
                }
            }
        }
    }

    fn handle_failure(
        &mut self,
        key: &CandidateKey,
        kind: FailureKind,
        retry_after_ms: Option<u64>,
        now_ms: u64,
        rand01: f64,
    ) -> Action {
        self.last_failure = Some(kind);
        let consecutive = self
            .candidates
            .get(key)
            .map(|s| s.consecutive_failures)
            .unwrap_or(0);
        let block_ms =
            Backoff::ceiling_ms(&self.policy, consecutive).max(retry_after_ms.unwrap_or(0));
        match kind.scope() {
            Scope::Account | Scope::Local => {
                if let Some(s) = self.candidates.get_mut(key) {
                    s.record_failure(kind, now_ms, block_ms);
                }
                self.state = State::Stopped;
                return Action::Stop {
                    reason: StopReason::Permanent { kind },
                };
            }
            Scope::ServerPermanent | Scope::ServerTransient => {
                if let Some(s) = self.candidates.get_mut(key) {
                    s.record_failure(kind, now_ms, block_ms);
                }
                self.block_server(&key.server_id.clone(), kind, now_ms, block_ms);
            }
            Scope::Path => {
                if let Some(s) = self.candidates.get_mut(key) {
                    s.record_failure(kind, now_ms, block_ms);
                }
            }
        }
        if kind == FailureKind::PinMismatch && !self.usable().any(|(_, s)| !s.blocked_permanently) {
            self.state = State::Stopped;
            return Action::Stop {
                reason: StopReason::Permanent { kind },
            };
        }
        self.next_attempt(now_ms, rand01, retry_after_ms)
    }

    pub fn handle(&mut self, ev: Event, now_ms: u64, rand01: f64) -> Action {
        match ev {
            Event::Start => {
                for s in self.candidates.values_mut() {
                    s.blocked_permanently = false;
                    s.blocked_until_ms = None;
                    s.consecutive_failures = 0;
                }
                self.backoff.reset();
                self.tried_this_round.clear();
                self.gave_up = false;
                self.last_failure = None;
                if self.state == State::Offline {
                    return Action::WaitForNetwork;
                }
                self.next_attempt(now_ms, rand01, None)
            }
            Event::Stop => {
                self.state = State::Stopped;
                self.gave_up = false;
                Action::Stop {
                    reason: StopReason::UserRequested,
                }
            }
            Event::Connected { key, rtt_ms } => {
                if let Some(s) = self.candidates.get_mut(&key) {
                    s.record_success(rtt_ms);
                }
                self.backoff.reset();
                self.tried_this_round.clear();
                self.measurements_since_connect = 0;
                self.state = State::Connected(key);
                Action::Stay
            }
            Event::ConnectFailed {
                key,
                kind,
                retry_after_ms,
            } => {
                if matches!(self.state, State::Stopped | State::Idle) {
                    return Action::Stay;
                }
                self.handle_failure(&key, kind, retry_after_ms, now_ms, rand01)
            }
            Event::SessionEnded {
                key,
                kind,
                connected_secs,
            } => {
                if let Some(s) = self.candidates.get_mut(&key) {
                    s.record_session_end(connected_secs, kind.is_some());
                }
                if matches!(self.state, State::Stopped) {
                    return Action::Stay;
                }
                match kind {
                    None => {
                        self.state = State::Idle;
                        Action::Stay
                    }
                    Some(FailureKind::SessionExpired) => {
                        // Planned rotation: reconnect to the same place at once.
                        self.state = State::Connecting(key.clone());
                        Action::Connect { key }
                    }
                    Some(k)
                        if k.scope() == Scope::Path
                            && self.state == State::Connected(key.clone()) =>
                    {
                        // First retry of a lost session goes straight to the same
                        // candidate: most drops are momentary.
                        if let Some(s) = self.candidates.get_mut(&key) {
                            s.last_failure = Some(k);
                        }
                        self.last_failure = Some(k);
                        self.tried_this_round.clear();
                        self.tried_this_round.insert(key.clone());
                        self.state = State::Connecting(key.clone());
                        Action::Connect { key }
                    }
                    Some(k) => self.handle_failure(&key, k, None, now_ms, rand01),
                }
            }
            Event::NetworkChanged { available: false } => {
                if matches!(self.state, State::Stopped) && !self.gave_up {
                    return Action::Stay;
                }
                self.state = State::Offline;
                Action::WaitForNetwork
            }
            Event::NetworkChanged { available: true } => {
                for s in self.candidates.values_mut() {
                    s.clear_path_blocks();
                }
                self.backoff.reset();
                self.tried_this_round.clear();
                match &self.state {
                    // Transports handle roaming themselves (WireGuard roams, NQX migrates).
                    State::Connected(_) | State::Connecting(_) => Action::Stay,
                    State::Stopped if !self.gave_up => Action::Stay,
                    _ => {
                        self.gave_up = false;
                        self.next_attempt(now_ms, rand01, None)
                    }
                }
            }
            Event::Measurement { key, rtt_ms, loss } => {
                if let Some(s) = self.candidates.get_mut(&key) {
                    if let Some(r) = rtt_ms {
                        s.add_rtt(r);
                    }
                    if let Some(l) = loss {
                        s.add_loss(l);
                    }
                }
                if self.state != State::Connected(key.clone()) {
                    return Action::Stay;
                }
                self.measurements_since_connect += 1;
                let bad = self
                    .candidates
                    .get(&key)
                    .and_then(|s| s.loss)
                    .unwrap_or(0.0)
                    >= SWITCH_LOSS;
                if bad && self.measurements_since_connect >= SWITCH_MIN_MEASUREMENTS {
                    // Switch only to an alternative with a good track record.
                    let alt =
                        rank(self.usable(), &self.prefs, now_ms)
                            .into_iter()
                            .find(|(k, _)| {
                                k != &key
                                    && self.candidates.get(k).is_some_and(|s| {
                                        s.availability.unwrap_or(0.0) >= 0.8
                                            && s.loss.unwrap_or(0.0) < SWITCH_LOSS / 2.0
                                    })
                            });
                    if let Some((alt, _)) = alt {
                        self.measurements_since_connect = 0;
                        self.state = State::Connecting(alt.clone());
                        return Action::Connect { key: alt };
                    }
                }
                Action::Stay
            }
            Event::Tick => match self.state {
                State::Waiting => self.next_attempt(now_ms, rand01, None),
                _ => Action::Stay,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str, t: &str) -> CandidateKey {
        CandidateKey::new(s, t)
    }

    fn sup() -> Supervisor {
        Supervisor::new(
            vec![k("a", "wireguard"), k("a", "nqx-quic"), k("b", "wireguard")],
            BackoffPolicy {
                base_ms: 1000,
                cap_ms: 8000,
                max_attempts: 3,
                max_elapsed_ms: 60_000,
            },
            Preferences::default(),
            None,
        )
    }

    /// Drives the supervisor with "every attempt times out" until it stops.
    /// Returns (attempts, waits, final action).
    fn drive_all_failing(s: &mut Supervisor, mut now: u64) -> (u32, u32, Action, u64) {
        let mut action = s.handle(Event::Start, now, 0.5);
        let (mut attempts, mut waits) = (0, 0);
        loop {
            action = match action {
                Action::Connect { key } => {
                    attempts += 1;
                    now += 10;
                    s.handle(
                        Event::ConnectFailed {
                            key,
                            kind: FailureKind::Timeout,
                            retry_after_ms: None,
                        },
                        now,
                        0.5,
                    )
                }
                Action::Wait { ms } => {
                    waits += 1;
                    now += ms;
                    s.handle(Event::Tick, now, 0.5)
                }
                other => return (attempts, waits, other, now),
            };
            assert!(attempts < 100, "runaway reconnect loop");
        }
    }

    #[test]
    fn fails_over_immediately_then_backs_off_then_gives_up() {
        let mut s = sup();
        // First round: all three candidates tried back-to-back without waiting.
        let a1 = s.handle(Event::Start, 0, 0.5);
        let Action::Connect { key: k1 } = a1 else {
            panic!("{a1:?}")
        };
        let a2 = s.handle(
            Event::ConnectFailed {
                key: k1.clone(),
                kind: FailureKind::Timeout,
                retry_after_ms: None,
            },
            1,
            0.5,
        );
        let Action::Connect { key: k2 } = a2 else {
            panic!("expected immediate failover, got {a2:?}")
        };
        assert_ne!(k1, k2);

        let mut s = sup();
        let (attempts, waits, last, now) = drive_all_failing(&mut s, 0);
        assert_eq!(
            last,
            Action::Stop {
                reason: StopReason::GaveUp {
                    last: Some(FailureKind::Timeout)
                }
            }
        );
        assert_eq!(waits, 3, "max_attempts bounds the number of backoff waits");
        assert!((3..=12).contains(&attempts), "{attempts}");
        // A network change gives a fresh budget.
        assert!(matches!(
            s.handle(Event::NetworkChanged { available: true }, now + 1, 0.5),
            Action::Connect { .. }
        ));
        // While stopped, ticks do nothing.
        let mut s2 = sup();
        drive_all_failing(&mut s2, 0);
        assert_eq!(s2.handle(Event::Tick, 10_000_000, 0.5), Action::Stay);
    }

    #[test]
    fn revoked_stops_immediately() {
        let mut s = sup();
        let Action::Connect { key } = s.handle(Event::Start, 0, 0.0) else {
            panic!()
        };
        let a = s.handle(
            Event::ConnectFailed {
                key,
                kind: FailureKind::Revoked,
                retry_after_ms: None,
            },
            1,
            0.0,
        );
        assert_eq!(
            a,
            Action::Stop {
                reason: StopReason::Permanent {
                    kind: FailureKind::Revoked
                }
            }
        );
    }

    #[test]
    fn subscription_inactive_stops_immediately() {
        let stop = Action::Stop {
            reason: StopReason::Permanent {
                kind: FailureKind::SubscriptionInactive,
            },
        };
        let mut s = sup();
        let Action::Connect { key } = s.handle(Event::Start, 0, 0.0) else {
            panic!()
        };
        let a = s.handle(
            Event::ConnectFailed {
                key,
                kind: FailureKind::SubscriptionInactive,
                retry_after_ms: None,
            },
            1,
            0.0,
        );
        assert_eq!(a, stop);
        // A live session closed with the code stops too (no reconnect loop).
        let mut s = sup();
        let Action::Connect { key } = s.handle(Event::Start, 0, 0.0) else {
            panic!()
        };
        s.handle(
            Event::Connected {
                key: key.clone(),
                rtt_ms: Some(30.0),
            },
            1,
            0.0,
        );
        let a = s.handle(
            Event::SessionEnded {
                key,
                kind: Some(FailureKind::SubscriptionInactive),
                connected_secs: 600.0,
            },
            2,
            0.0,
        );
        assert_eq!(a, stop);
        // After renewing, the user starts again and the supervisor connects.
        assert!(matches!(
            s.handle(Event::Start, 3, 0.0),
            Action::Connect { .. }
        ));
    }

    #[test]
    fn server_full_moves_to_other_server() {
        let mut s = sup();
        let Action::Connect { key } = s.handle(Event::Start, 0, 0.0) else {
            panic!()
        };
        let server = key.server_id.clone();
        let a = s.handle(
            Event::ConnectFailed {
                key,
                kind: FailureKind::ServerFull,
                retry_after_ms: Some(30_000),
            },
            1,
            0.0,
        );
        match a {
            Action::Connect { key } => assert_ne!(key.server_id, server, "whole server is skipped"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn dropped_session_retries_same_candidate_first() {
        let mut s = sup();
        let Action::Connect { key } = s.handle(Event::Start, 0, 0.0) else {
            panic!()
        };
        s.handle(
            Event::Connected {
                key: key.clone(),
                rtt_ms: Some(30.0),
            },
            1,
            0.0,
        );
        let a = s.handle(
            Event::SessionEnded {
                key: key.clone(),
                kind: Some(FailureKind::IdleTimeout),
                connected_secs: 600.0,
            },
            2,
            0.0,
        );
        assert_eq!(a, Action::Connect { key });
    }

    #[test]
    fn offline_waits_for_network_and_does_not_burn_budget() {
        let mut s = sup();
        let Action::Connect { key } = s.handle(Event::Start, 0, 0.0) else {
            panic!()
        };
        s.handle(
            Event::Connected {
                key: key.clone(),
                rtt_ms: None,
            },
            1,
            0.0,
        );
        assert_eq!(
            s.handle(Event::NetworkChanged { available: false }, 2, 0.0),
            Action::WaitForNetwork
        );
        assert_eq!(s.handle(Event::Tick, 3, 0.0), Action::Stay);
        assert!(matches!(
            s.handle(Event::NetworkChanged { available: true }, 4, 0.0),
            Action::Connect { .. }
        ));
    }

    #[test]
    fn manual_transport_restricts_candidates() {
        let mut s = Supervisor::new(
            vec![k("a", "wireguard"), k("a", "nqx-quic")],
            BackoffPolicy::default(),
            Preferences::default(),
            Some("nqx-quic".into()),
        );
        assert_eq!(
            s.handle(Event::Start, 0, 0.0),
            Action::Connect {
                key: k("a", "nqx-quic")
            }
        );
    }

    #[test]
    fn sustained_loss_switches_to_healthy_alternative() {
        let mut s = sup();
        // Give b/wireguard a good track record.
        s.handle(
            Event::Connected {
                key: k("b", "wireguard"),
                rtt_ms: Some(40.0),
            },
            0,
            0.0,
        );
        s.handle(
            Event::Connected {
                key: k("b", "wireguard"),
                rtt_ms: Some(40.0),
            },
            0,
            0.0,
        );
        s.handle(
            Event::Measurement {
                key: k("b", "wireguard"),
                rtt_ms: Some(40.0),
                loss: Some(0.0),
            },
            0,
            0.0,
        );
        s.handle(
            Event::Connected {
                key: k("a", "wireguard"),
                rtt_ms: Some(40.0),
            },
            1,
            0.0,
        );
        let mut actions = Vec::new();
        for i in 0..6 {
            actions.push(s.handle(
                Event::Measurement {
                    key: k("a", "wireguard"),
                    rtt_ms: Some(80.0),
                    loss: Some(0.4),
                },
                2 + i,
                0.0,
            ));
        }
        // No switch before enough evidence, then exactly one switch.
        assert!(
            actions[..4].iter().all(|a| *a == Action::Stay),
            "{actions:?}"
        );
        assert_eq!(
            actions[4],
            Action::Connect {
                key: k("b", "wireguard")
            }
        );
        assert_eq!(
            actions
                .iter()
                .filter(|a| matches!(a, Action::Connect { .. }))
                .count(),
            1
        );
    }
}

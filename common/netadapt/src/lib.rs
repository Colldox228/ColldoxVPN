//! # nyqorix-netadapt — Network Adaptation
//!
//! Pure decision logic shared (via test vectors in `tests/vectors/netadapt`)
//! with the Android implementation in `android/core`:
//!
//! * [`failure`] — what a failure means (path, server, account, local);
//! * [`backoff`] — reconnect delays with jitter and a hard stop;
//! * [`score`] — choosing a (server, transport) from measurements;
//! * [`diagnose`] — explaining what works on the current network;
//! * [`supervisor`] — the reconnect state machine combining all of the above.

pub mod backoff;
pub mod diagnose;
pub mod failure;
pub mod score;
pub mod supervisor;

pub use backoff::{Backoff, BackoffPolicy};
pub use diagnose::{diagnose, Diagnosis, ProbeOutcome, ProbeReport, ProbeResult, Verdict};
pub use failure::{classify_auth_failure, FailureKind, Scope};
pub use score::{rank, score, CandidateKey, CandidateStats, Preferences};
pub use supervisor::{Action, Event, StopReason, Supervisor};

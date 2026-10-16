//! In-memory state of the bot shared by the polling runner, the webhook
//! router and the background senders of one [`PortalApp`]: the per-user
//! «awaiting input» state, the per-user rate limit, per-user locks (one
//! update of a user at a time) and wake-ups of the outbox sender.
//!
//! [`crate::run`] and [`crate::webhook_router`] receive only the app
//! state; [`Bot::for_app`] finds the shared runtime of that app (or makes
//! one), so both see the same state.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use nyqorix_portal_core::domain::UserLocks;
use nyqorix_portal_core::{AppState, PortalApp};
use tokio::sync::Notify;

/// Actions per user per window (design §8: 30 per minute).
pub const RATE_LIMIT_ACTIONS: usize = 30;
pub const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
/// How long the bot waits for a typed amount or name.
pub const AWAIT_TTL: Duration = Duration::from_secs(15 * 60);

/// What the next text message of a user means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Awaiting {
    /// «Другая сумма»: an amount in rubles.
    TopupAmount,
    /// A new name for this device.
    RenameDevice(String),
}

/// Result of a rate-limit check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rate {
    Allowed,
    /// Over the limit; `warn` is true for the first refusal in a window
    /// (tell the user once, then stay silent).
    Limited {
        warn: bool,
    },
}

#[derive(Default)]
struct UserRate {
    hits: VecDeque<Instant>,
    warned: bool,
}

/// Sliding-window limiter: `limit` actions per `window` per user.
pub struct RateLimiter {
    limit: usize,
    window: Duration,
    users: Mutex<HashMap<i64, UserRate>>,
}

impl RateLimiter {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            limit,
            window,
            users: Mutex::new(HashMap::new()),
        }
    }

    pub fn check(&self, user: i64) -> Rate {
        self.check_at(user, Instant::now())
    }

    fn check_at(&self, user: i64, now: Instant) -> Rate {
        let mut map = self.users.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > 50_000 {
            let window = self.window;
            map.retain(|_, r| {
                r.hits
                    .back()
                    .is_some_and(|t| now.duration_since(*t) < window)
            });
        }
        let r = map.entry(user).or_default();
        while r
            .hits
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.window)
        {
            r.hits.pop_front();
        }
        if r.hits.len() >= self.limit {
            let warn = !r.warned;
            r.warned = true;
            return Rate::Limited { warn };
        }
        r.warned = false;
        r.hits.push_back(now);
        Rate::Allowed
    }
}

/// Shared runtime state of one app.
pub(crate) struct Inner {
    pub app: AppState,
    awaiting: Mutex<HashMap<i64, (Awaiting, Instant)>>,
    pub limiter: RateLimiter,
    pub locks: UserLocks,
    /// Wakes the outbox sender (a payment was credited, …).
    pub outbox_wake: Notify,
    /// Wakes the broadcast sender.
    pub broadcast_wake: Notify,
}

/// Handle to the bot of one app. Cheap to clone.
#[derive(Clone)]
pub struct Bot {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Bot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bot").finish_non_exhaustive()
    }
}

type Registry = Vec<(Weak<PortalApp>, Weak<Inner>)>;

static REGISTRY: Mutex<Registry> = Mutex::new(Vec::new());

impl Bot {
    /// The bot of `app`: the same runtime state for every caller while any
    /// handle is alive (the webhook router and the runner share it).
    pub fn for_app(app: &AppState) -> Bot {
        let mut reg = REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
        reg.retain(|(a, b)| a.strong_count() > 0 && b.strong_count() > 0);
        for (a, b) in reg.iter() {
            if let (Some(a), Some(b)) = (a.upgrade(), b.upgrade()) {
                if Arc::ptr_eq(&a, app) {
                    return Bot { inner: b };
                }
            }
        }
        let inner = Arc::new(Inner {
            app: app.clone(),
            awaiting: Mutex::new(HashMap::new()),
            limiter: RateLimiter::new(RATE_LIMIT_ACTIONS, RATE_LIMIT_WINDOW),
            locks: UserLocks::default(),
            outbox_wake: Notify::new(),
            broadcast_wake: Notify::new(),
        });
        reg.push((Arc::downgrade(app), Arc::downgrade(&inner)));
        Bot { inner }
    }

    pub fn app(&self) -> &AppState {
        &self.inner.app
    }

    /// Wakes the outbox sender now (instead of its next poll).
    pub fn wake_outbox(&self) {
        self.inner.outbox_wake.notify_one();
    }

    /// Wakes the broadcast sender (a broadcast was queued).
    pub fn wake_broadcasts(&self) {
        self.inner.broadcast_wake.notify_one();
    }

    pub(crate) fn set_awaiting(&self, tg_id: i64, a: Awaiting) {
        let mut m = self
            .inner
            .awaiting
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if m.len() > 10_000 {
            m.retain(|_, (_, t)| t.elapsed() < AWAIT_TTL);
        }
        m.insert(tg_id, (a, Instant::now()));
    }

    /// The pending input state, if any and not expired; it stays set until
    /// [`Bot::clear_awaiting`] (invalid input can be retried).
    pub(crate) fn awaiting(&self, tg_id: i64) -> Option<Awaiting> {
        let mut m = self
            .inner
            .awaiting
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match m.get(&tg_id) {
            Some((a, t)) if t.elapsed() < AWAIT_TTL => Some(a.clone()),
            Some(_) => {
                m.remove(&tg_id);
                None
            }
            None => None,
        }
    }

    pub(crate) fn clear_awaiting(&self, tg_id: i64) {
        self.inner
            .awaiting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&tg_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_window() {
        let l = RateLimiter::new(3, Duration::from_secs(60));
        let t0 = Instant::now();
        for i in 0..3 {
            assert_eq!(l.check_at(1, t0 + Duration::from_secs(i)), Rate::Allowed);
        }
        assert_eq!(
            l.check_at(1, t0 + Duration::from_secs(5)),
            Rate::Limited { warn: true }
        );
        assert_eq!(
            l.check_at(1, t0 + Duration::from_secs(6)),
            Rate::Limited { warn: false }
        );
        // Another user is independent.
        assert_eq!(l.check_at(2, t0 + Duration::from_secs(6)), Rate::Allowed);
        // The first hit leaves the window after 60 s; then the window is
        // full again (hits at 1 s, 2 s, 60 s) and the warning is repeated.
        assert_eq!(l.check_at(1, t0 + Duration::from_secs(60)), Rate::Allowed);
        assert_eq!(
            l.check_at(1, t0 + Duration::from_millis(60_500)),
            Rate::Limited { warn: true }
        );
    }
}

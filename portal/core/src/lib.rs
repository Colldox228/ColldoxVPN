//! Nyqorix Portal core (docs/PORTAL_DESIGN.md §3).
//!
//! Everything the Telegram bot, the website and the server binary share:
//!
//! * [`config`] — `/etc/nyqorix/portal.toml` and secret files;
//! * [`db`] — SQLite schema (§5), migrations, connection handling;
//! * [`money`] — integer money ([`money::Money`], minor units) and its
//!   Russian formatting;
//! * [`domain`] — the facade [`domain::Portal`] (§7) with the billing,
//!   device, payment, referral, login and metrics rules (§6);
//! * [`control`] — the control plane client behind the [`control::ControlPlane`] trait;
//! * [`payments`] — Telegram Stars and CryptoBot specifics;
//! * [`telegram`] — typed Bot API client;
//! * [`qr`] — QR codes as PNG and SVG;
//! * [`scheduler`] — periodic work ([`scheduler::tick`]);
//! * [`app`] — the shared application state ([`app::PortalApp`]);
//! * `testing` (feature `testing`) — MockTelegram, FakeControlPlane and
//!   portal factories for tests.
//!
//! Rules that hold everywhere: money is `i64` minor units, never floats;
//! secrets (tokens, profiles with private keys) never reach logs; every
//! balance change is a ledger row written in the same transaction as the
//! cached balance.

pub mod app;
pub mod config;
pub mod control;
pub mod db;
pub mod domain;
pub mod httpc;
pub mod money;
pub mod payments;
pub mod qr;
pub mod scheduler;
pub mod telegram;
pub mod util;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use app::{AppState, PortalApp};
pub use config::PortalConfig;
pub use domain::{Portal, PortalError};
pub use money::Money;

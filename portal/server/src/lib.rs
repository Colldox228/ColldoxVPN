//! Nyqorix VPN portal service (docs/PORTAL_DESIGN.md §3): the binary
//! `nyqorix-portal` puts the Telegram bot, the website and the scheduler
//! together.
//!
//! * [`server`] — the running service: one HTTP listener (website +, in
//!   webhook mode, `POST /tg/webhook`), the bot's background work
//!   ([`nyqorix_portal_bot::run`]) and the scheduler
//!   ([`nyqorix_portal_core::scheduler::tick`] every 30 s), stopped
//!   together on SIGTERM/SIGINT.
//! * [`ops`] — the administrative commands that work without Telegram and
//!   the control plane: `init`, `check-config`, `add-owner`, `login-link`.
//!
//! The library exists so that the end-to-end test (`tests/e2e.rs`) runs
//! exactly the code the binary runs.

pub mod ops;
pub mod server;

pub use server::{http_router, start, stop_signal, Running, StopHandle, SCHEDULER_INTERVAL};

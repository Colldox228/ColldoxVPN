//! Test helpers (cargo feature `testing`; always available to this crate's
//! own tests). Never enabled in release builds.
//!
//! * [`MockTelegram`] — an axum server on `127.0.0.1:0` that imitates the
//!   Bot API methods of design §8: records every call with its parameters
//!   (JSON or multipart, uploaded files included), hands out injected
//!   updates through `getUpdates` (long polling with `offset`), answers
//!   with canned results, injects failures (429 with `retry_after`, 403,
//!   any error) and simulates Telegram Stars payments
//!   (`pre_checkout_query` → `answerPreCheckoutQuery(ok)` →
//!   `successful_payment`).
//! * [`MockCryptoBot`] — the Crypto Pay API (`getMe`, `createInvoice`,
//!   `getInvoices`) with invoices that tests mark paid or expired, and
//!   signed webhook bodies.
//! * [`FakeControlPlane`] — an in-memory [`crate::control::ControlPlane`]
//!   (devices with owner / suspension / revocation, servers, sessions).
//! * [`TestApp`] — a complete [`crate::PortalApp`] on a temporary database
//!   with a manual clock, wired to the mocks above (or to any control
//!   plane, e.g. a real in-process one).

mod factories;
mod fake_control;
mod mock_cryptobot;
mod mock_telegram;

pub use factories::{
    test_config, test_secrets, write_secret_files, TestApp, TestAppBuilder, CONTROL_TOKEN,
    OWNER_TG_ID, TEST_START, WEBHOOK_SECRET,
};
pub use fake_control::{FakeControlPlane, FAKE_SERVER_ID};
pub use mock_cryptobot::{MockCryptoBot, MOCK_CRYPTOBOT_TOKEN};
pub use mock_telegram::{
    callback_update, chat_member_update, post_update, pre_checkout_update,
    successful_payment_update, text_update, MockTelegram, RecordedFile, SimulatedPayment, TgCall,
};

use nyqorix_common::keys::{wg_generate_private, wg_public_key};
use nyqorix_common::profile::{NqxEndpoint, Policy, WgEndpoint, PROFILE_VERSION};
use nyqorix_common::{Profile, Secret32, ServerEntry};

use crate::telegram::User;

/// Telegram id of the mock bot (the part of [`MOCK_BOT_TOKEN`] before `:`).
pub const MOCK_BOT_ID: i64 = 1_000_001;
/// Token [`MockTelegram`] accepts (shaped like a real one).
pub const MOCK_BOT_TOKEN: &str = "1000001:AAMockTokenForTestsOnly_0123456789";
/// `username` returned by the mock's `getMe`.
pub const MOCK_BOT_USERNAME: &str = "nyqorix_test_bot";

/// A Telegram user as it appears in updates.
pub fn tg_user(id: i64, first_name: &str) -> User {
    User {
        id,
        is_bot: false,
        first_name: first_name.into(),
        last_name: None,
        username: Some(format!("user{id}")),
        language_code: Some("ru".into()),
    }
}

/// The server entry every fake profile lists (WireGuard and NQX).
pub fn sample_server(id: &str, name: &str, host: &str) -> ServerEntry {
    ServerEntry {
        id: id.into(),
        name: name.into(),
        country: Some("DE".into()),
        host: host.into(),
        egress_ips: vec![],
        wg: Some(WgEndpoint {
            port: 51820,
            public_key: wg_public_key(&wg_generate_private()),
            alt_ports: vec![],
            ipv4: Some("10.77.0.2/32".parse().expect("valid tunnel address")),
            ipv6: Some("fd77::2/128".parse().expect("valid tunnel address")),
            mtu: 1420,
            gateway: None,
        }),
        nqx: Some(NqxEndpoint {
            quic_port: Some(443),
            tls_port: Some(443),
            pins: vec!["ab".repeat(32)],
        }),
    }
}

/// A valid profile with fresh random keys (what the control plane issues).
pub fn sample_profile(device_id: &str, device_name: &str) -> Profile {
    profile_for(
        device_id,
        device_name,
        vec![sample_server(FAKE_SERVER_ID, "Frankfurt", "203.0.113.10")],
    )
}

pub(crate) fn profile_for(
    device_id: &str,
    device_name: &str,
    servers: Vec<ServerEntry>,
) -> Profile {
    Profile {
        v: PROFILE_VERSION,
        provider: "Nyqorix VPN".into(),
        device_id: device_id.into(),
        device_name: crate::util::truncate_bytes(device_name, 64).to_string(),
        issued_at: crate::util::unix_now().max(0) as u64,
        wg_private_key: wg_generate_private(),
        wg_preshared_key: Secret32::random(),
        nqx_key_seed: Secret32::random(),
        wg_probe_key: Some(wg_generate_private()),
        dns: vec!["1.1.1.1".parse().expect("valid address")],
        servers,
        policy: Policy::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_profiles_are_valid_and_unique() {
        let a = sample_profile("dev-1", "Телефон");
        a.validate().unwrap();
        let b = sample_profile("dev-1", "Телефон");
        assert_ne!(a.wg_private_key, b.wg_private_key);
        let back = Profile::parse_any(&a.to_link()).unwrap();
        assert_eq!(back, a);
        let conf = nyqorix_common::profile::wireguard_config(&a, FAKE_SERVER_ID).unwrap();
        assert!(conf.contains("[Interface]") && conf.contains("Endpoint = 203.0.113.10:51820"));
        assert!(crate::config::valid_bot_token(MOCK_BOT_TOKEN));
        assert_eq!(
            MOCK_BOT_TOKEN.split(':').next().unwrap(),
            MOCK_BOT_ID.to_string()
        );
        assert_eq!(tg_user(5, "A").display_name(), "A");
    }
}

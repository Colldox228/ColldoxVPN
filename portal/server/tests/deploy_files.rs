//! The files `deploy/install.sh --portal` installs agree with the program
//! and with each other (docs/PORTAL_DESIGN.md §4, §11):
//!
//! * `deploy/config/portal.example.toml`, after the installer's
//!   substitutions, is a valid configuration with the design's defaults, in
//!   every shape the installer writes (local only, with a domain, no owner
//!   yet), and `add-owner` can edit it;
//! * the systemd unit runs the binary as designed and only grants the paths
//!   the configuration uses;
//! * the Caddyfile proxies to the configured listener, carries the marker
//!   `uninstall.sh` looks for, and keeps no access log;
//! * the control plane's `portal_token_file` in its template is the file
//!   the deploy scripts manage.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use nyqorix_portal::ops;
use nyqorix_portal_core::config::BotMode;
use nyqorix_portal_core::PortalConfig;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// portal.example.toml as install.sh renders it (its sed substitutions).
fn render(public_url: &str, mode: &str, api: &str, owners: &str) -> String {
    let t = read("deploy/config/portal.example.toml");
    for p in ["@PUBLIC_URL@", "@BOT_MODE@", "@BOT_API@", "@OWNERS@"] {
        assert_eq!(t.matches(p).count(), 1, "{p} once in the template");
    }
    t.replace("@PUBLIC_URL@", public_url)
        .replace("@BOT_MODE@", mode)
        .replace("@BOT_API@", api)
        .replace("@OWNERS@", owners)
}

#[test]
fn example_config_local_only() {
    let c = PortalConfig::from_toml(&render(
        "",
        "polling",
        "https://api.telegram.org",
        "123456789",
    ))
    .unwrap();
    assert_eq!(c.listen, "127.0.0.1:8090".parse::<SocketAddr>().unwrap());
    assert!(!c.has_public_site());
    assert_eq!(c.telegram.mode, BotMode::Polling);
    assert_eq!(c.telegram.owners, vec![123_456_789]);
    assert_eq!(c.telegram.api_base, "https://api.telegram.org");
    assert_eq!(c.database, Path::new("/var/lib/nyqorix-portal/portal.db"));
    assert_eq!(c.data_dir, Path::new("/var/lib/nyqorix-portal"));
    assert!(c.trust_proxy);
    assert_eq!(c.currency, "RUB");
    assert_eq!(c.control.url, "http://127.0.0.1:7800");
    assert_eq!(
        c.control.token_file,
        Path::new("/etc/nyqorix/portal/control.token")
    );
    assert_eq!(
        c.telegram.token_file,
        Path::new("/etc/nyqorix/portal/bot.token")
    );
    assert_eq!(
        c.telegram.webhook_secret_file,
        Path::new("/etc/nyqorix/portal/webhook.secret")
    );
    assert_eq!(
        c.payments.cryptobot.token_file,
        Path::new("/etc/nyqorix/portal/cryptobot.token")
    );
    assert!(c.payments.stars.enabled);
    assert!(!c.payments.cryptobot.enabled);
    // The template spells out the program's own defaults: an empty file
    // gives the same configuration apart from what install.sh fills in.
    let mut defaults = PortalConfig::from_toml("").unwrap();
    defaults.telegram.owners = vec![123_456_789];
    assert_eq!(c, defaults);
}

#[test]
fn example_config_with_domain_and_cryptobot() {
    let text = render(
        "https://vpn.example.com",
        "webhook",
        "http://127.0.0.1:41234",
        "1, 2",
    );
    // install.sh --cryptobot-token-file sets the one `enabled = false` (CryptoBot's).
    assert_eq!(text.matches("enabled = false\n").count(), 1);
    let text = text.replace("enabled = false\n", "enabled = true\n");
    let c = PortalConfig::from_toml(&text).unwrap();
    assert!(c.has_public_site() && c.secure_cookies());
    assert_eq!(c.telegram.mode, BotMode::Webhook);
    assert_eq!(c.telegram.owners, vec![1, 2]);
    assert_eq!(c.telegram.api_base, "http://127.0.0.1:41234");
    assert!(c.payments.cryptobot.enabled);
    assert_eq!(c.payments.cryptobot.assets, vec!["USDT", "TON"]);
}

#[test]
fn example_config_without_owner_and_add_owner() {
    let text = render("", "polling", "https://api.telegram.org", "");
    let c = PortalConfig::from_toml(&text).unwrap();
    assert!(c.telegram.owners.is_empty());
    // `nyqorix-portal add-owner` / `init --owner` edit the installed file in
    // place and keep its comments.
    let edited = ops::add_owner_to_toml(&text, 42).unwrap().unwrap();
    assert_eq!(
        PortalConfig::from_toml(&edited).unwrap().telegram.owners,
        vec![42]
    );
    assert!(edited.contains("# Bot token from @BotFather."));
    assert_eq!(edited.lines().count(), text.lines().count());
}

#[test]
fn systemd_unit_matches_the_layout() {
    let unit = read("deploy/systemd/nyqorix-portal.service");
    let has = |line: &str| unit.lines().any(|l| l.trim() == line);
    for line in [
        "User=nyqorix-portal",
        "Group=nyqorix-portal",
        "ExecStartPre=/opt/nyqorix/current/bin/nyqorix-portal --config /etc/nyqorix/portal.toml check-config",
        "ExecStart=/opt/nyqorix/current/bin/nyqorix-portal --config /etc/nyqorix/portal.toml run",
        "CapabilityBoundingSet=",
        "AmbientCapabilities=",
        "NoNewPrivileges=yes",
        "ProtectSystem=strict",
        "RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX",
        "SystemCallFilter=@system-service",
        "ReadWritePaths=/var/lib/nyqorix-portal",
        "TemporaryFileSystem=/etc/nyqorix:ro",
        "BindReadOnlyPaths=/etc/nyqorix/portal.toml /etc/nyqorix/portal",
    ] {
        assert!(has(line), "unit has `{line}`");
    }
    // Everything the configuration points at is inside what the unit grants.
    let c =
        PortalConfig::from_toml(&render("", "polling", "https://api.telegram.org", "1")).unwrap();
    for p in [&c.database, &c.data_dir] {
        assert!(p.starts_with("/var/lib/nyqorix-portal"), "{}", p.display());
    }
    for p in [
        &c.control.token_file,
        &c.telegram.token_file,
        &c.telegram.webhook_secret_file,
        &c.payments.cryptobot.token_file,
    ] {
        assert!(p.starts_with("/etc/nyqorix/portal/"), "{}", p.display());
    }
    // The shutdown grace (15 s per part) fits systemd's stop timeout.
    let stop: u64 = unit
        .lines()
        .find_map(|l| l.strip_prefix("TimeoutStopSec="))
        .and_then(|v| v.parse().ok())
        .expect("TimeoutStopSec");
    assert!(stop >= 3 * nyqorix_portal::server::SHUTDOWN_GRACE.as_secs());
}

#[test]
fn caddyfile_proxies_to_the_listener() {
    let caddy = read("deploy/config/Caddyfile.portal");
    let listen = PortalConfig::from_toml(&render("", "polling", "https://api.telegram.org", "1"))
        .unwrap()
        .listen;
    assert!(caddy.contains(&format!("reverse_proxy {listen}")));
    assert!(caddy.contains("header_up X-Forwarded-For {remote_host}"));
    assert!(caddy.contains("Strict-Transport-Security"));
    assert!(caddy.contains("@DOMAIN@ {"));
    // uninstall.sh and install.sh recognise their own Caddyfile by this.
    assert!(caddy.contains("nyqorix-portal"));
    // No access log: one-time sign-in links are in URLs.
    assert!(!caddy.lines().any(|l| l.trim_start().starts_with("log")));
}

#[test]
fn control_plane_token_file_is_the_managed_one() {
    let control = read("deploy/config/control.example.toml");
    assert!(control.contains("# portal_token_file = \"/etc/nyqorix/portal.token\""));
    let lib = read("deploy/lib.sh");
    assert!(lib.contains("CONTROL_PORTAL_TOKEN=\"$ETC/portal.token\""));
    assert!(lib.contains("PORTAL_CONTROL_TOKEN=\"$PORTAL_ETC/control.token\""));
    assert!(lib.contains("PORTAL_ETC=\"$ETC/portal\""));
    // The release ships the binary the scripts expect.
    assert!(read("scripts/release.sh").contains("nyqorix-portal"));
    assert!(lib
        .contains("BINARIES=(nyqorix-node nyqorix-control nyqctl nyqorix-client nyqorix-portal)"));
}

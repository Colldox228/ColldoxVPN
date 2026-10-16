//! Portal configuration (`/etc/nyqorix/portal.toml`, design §4) and secret
//! files.
//!
//! Secrets (bot token, control plane token, webhook secret, CryptoBot
//! token) live in separate files readable only by the service user: a file
//! that group or others can access is refused, like in the control plane.
//! Secret values are [`SecretString`]s and never appear in logs or errors.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::util::SecretString;

/// Largest accepted secret file.
const MAX_SECRET_FILE: u64 = 4096;

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PortalConfig {
    /// HTTP listener (behind Caddy, or local only).
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// Public address of the site, e.g. `https://vpn.example.com`. Empty —
    /// the site is local only, the bot uses long polling and hides the
    /// «Личный кабинет» button.
    #[serde(default)]
    pub public_url: String,
    #[serde(default = "default_database")]
    pub database: PathBuf,
    /// Uploads (APK) live in `data_dir/downloads`.
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// Take the client address from `X-Forwarded-For`, but only for
    /// connections from 127.0.0.1 (Caddy).
    #[serde(default = "default_true")]
    pub trust_proxy: bool,
    /// ISO 4217 code. Prices, texts and the `₽` sign are ruble-based, so
    /// only `RUB` is accepted in this version.
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default)]
    pub control: ControlConfig,
    #[serde(default)]
    pub telegram: TelegramConfig,
    #[serde(default)]
    pub payments: PaymentsConfig,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    /// Admin API of `nyqorix-control` (loopback).
    #[serde(default = "default_control_url")]
    pub url: String,
    /// The separate «portal» token (`portal_token_file` in control.toml).
    #[serde(default = "default_control_token")]
    pub token_file: PathBuf,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            url: default_control_url(),
            token_file: default_control_token(),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum BotMode {
    /// `getUpdates` long polling (works without a public address).
    #[default]
    Polling,
    /// Telegram posts updates to `public_url/tg/webhook`.
    Webhook,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TelegramConfig {
    #[serde(default = "default_bot_token")]
    pub token_file: PathBuf,
    #[serde(default)]
    pub mode: BotMode,
    /// `secret_token` for `setWebhook`; required in webhook mode.
    #[serde(default = "default_webhook_secret")]
    pub webhook_secret_file: PathBuf,
    /// Bot API base URL; tests point it at a mock server.
    #[serde(default = "default_tg_api")]
    pub api_base: String,
    /// Telegram user ids with full rights in the admin panel.
    #[serde(default)]
    pub owners: Vec<i64>,
    /// Bot username without `@`, used when `getMe` is unreachable at start
    /// (normally the name comes from `getMe`).
    #[serde(default)]
    pub username: Option<String>,
}

impl Default for TelegramConfig {
    fn default() -> Self {
        Self {
            token_file: default_bot_token(),
            mode: BotMode::Polling,
            webhook_secret_file: default_webhook_secret(),
            api_base: default_tg_api(),
            owners: vec![],
            username: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct PaymentsConfig {
    #[serde(default)]
    pub stars: StarsConfig,
    #[serde(default)]
    pub cryptobot: CryptoBotConfig,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StarsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for StarsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CryptoBotConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_cryptobot_token")]
    pub token_file: PathBuf,
    /// Mainnet `https://pay.crypt.bot/api`, testnet
    /// `https://testnet-pay.crypt.bot/api`.
    #[serde(default = "default_cryptobot_api")]
    pub api_base: String,
    #[serde(default = "default_assets")]
    pub assets: Vec<String>,
}

impl Default for CryptoBotConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            token_file: default_cryptobot_token(),
            api_base: default_cryptobot_api(),
            assets: default_assets(),
        }
    }
}

fn default_listen() -> SocketAddr {
    "127.0.0.1:8090".parse().expect("valid default address")
}
fn default_database() -> PathBuf {
    "/var/lib/nyqorix-portal/portal.db".into()
}
fn default_data_dir() -> PathBuf {
    "/var/lib/nyqorix-portal".into()
}
fn default_true() -> bool {
    true
}
fn default_currency() -> String {
    "RUB".into()
}
fn default_control_url() -> String {
    "http://127.0.0.1:7800".into()
}
fn default_control_token() -> PathBuf {
    "/etc/nyqorix/portal/control.token".into()
}
fn default_bot_token() -> PathBuf {
    "/etc/nyqorix/portal/bot.token".into()
}
fn default_webhook_secret() -> PathBuf {
    "/etc/nyqorix/portal/webhook.secret".into()
}
fn default_tg_api() -> String {
    "https://api.telegram.org".into()
}
fn default_cryptobot_token() -> PathBuf {
    "/etc/nyqorix/portal/cryptobot.token".into()
}
fn default_cryptobot_api() -> String {
    "https://pay.crypt.bot/api".into()
}
fn default_assets() -> Vec<String> {
    vec!["USDT".into(), "TON".into()]
}

fn valid_base_url(u: &str) -> bool {
    let rest = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"));
    match rest {
        Some(r) => {
            let host = r.split('/').next().unwrap_or("");
            !host.is_empty()
                && !u.contains(['?', '#', ' ', '"', '\'', '<', '>', '\\'])
                && !u.chars().any(char::is_control)
        }
        None => false,
    }
}

impl PortalConfig {
    /// Reads, parses and validates the file. Unknown keys are errors.
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_toml(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        let mut c: PortalConfig = toml::from_str(text).context("parsing portal configuration")?;
        c.normalize();
        c.validate()?;
        Ok(c)
    }

    /// Removes trailing slashes from URLs so that paths can be appended.
    pub fn normalize(&mut self) {
        for u in [
            &mut self.public_url,
            &mut self.control.url,
            &mut self.telegram.api_base,
            &mut self.payments.cryptobot.api_base,
        ] {
            let t = u.trim().trim_end_matches('/').to_string();
            *u = t;
        }
        if let Some(name) = &self.telegram.username {
            self.telegram.username = Some(name.trim().trim_start_matches('@').to_string());
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !self.public_url.is_empty() {
            if !valid_base_url(&self.public_url) {
                bail!("public_url must look like https://vpn.example.com");
            }
            let path = self
                .public_url
                .split("://")
                .nth(1)
                .and_then(|r| r.split_once('/'))
                .map(|(_, p)| p)
                .unwrap_or("");
            if !path.is_empty() {
                bail!("public_url must not contain a path (the portal is served at the site root)");
            }
        }
        if self.telegram.mode == BotMode::Webhook {
            if self.public_url.is_empty() {
                bail!(
                    "telegram.mode = \"webhook\" needs public_url (Telegram must reach the site)"
                );
            }
            if !self.public_url.starts_with("https://") {
                bail!("telegram.mode = \"webhook\" needs an https:// public_url");
            }
        }
        if self.currency != "RUB" {
            bail!(
                "currency \"{}\" is not supported: prices and texts are in rubles (use \"RUB\")",
                self.currency
            );
        }
        if !valid_base_url(&self.control.url) {
            bail!("control.url must be an http(s) URL, e.g. http://127.0.0.1:7800");
        }
        if !valid_base_url(&self.telegram.api_base) {
            bail!("telegram.api_base must be an http(s) URL");
        }
        if self.telegram.owners.iter().any(|&o| o <= 0) {
            bail!("telegram.owners must be positive Telegram user ids");
        }
        if let Some(u) = &self.telegram.username {
            if u.is_empty()
                || u.len() > 32
                || !u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                bail!("telegram.username must be the bot username (letters, digits, _)");
            }
        }
        let cb = &self.payments.cryptobot;
        if !valid_base_url(&cb.api_base) {
            bail!("payments.cryptobot.api_base must be an http(s) URL");
        }
        if cb.enabled {
            if cb.assets.is_empty() || cb.assets.len() > 16 {
                bail!("payments.cryptobot.assets must list 1..16 assets, e.g. [\"USDT\", \"TON\"]");
            }
            for a in &cb.assets {
                if a.is_empty()
                    || a.len() > 10
                    || !a
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                {
                    bail!("payments.cryptobot.assets: \"{a}\" is not an asset code like USDT");
                }
            }
        }
        Ok(())
    }

    /// `public_url` is set: the site (cabinet, admin, widget) is reachable
    /// from the internet.
    pub fn has_public_site(&self) -> bool {
        !self.public_url.is_empty()
    }

    /// Cookies get `Secure` when the public site is https.
    pub fn secure_cookies(&self) -> bool {
        self.public_url.starts_with("https://")
    }

    pub fn is_owner(&self, tg_id: i64) -> bool {
        self.telegram.owners.contains(&tg_id)
    }

    /// Directory for uploaded files (APK).
    pub fn downloads_dir(&self) -> PathBuf {
        self.data_dir.join("downloads")
    }
}

/// Secrets the portal needs at run time, read from their files.
#[derive(Debug, Clone)]
pub struct Secrets {
    pub bot_token: SecretString,
    pub control_token: SecretString,
    /// Present when the file exists (required in webhook mode).
    pub webhook_secret: Option<SecretString>,
    /// Present when CryptoBot is enabled.
    pub cryptobot_token: Option<SecretString>,
}

impl Secrets {
    pub fn load(cfg: &PortalConfig) -> Result<Self> {
        let bot_token = read_secret_file(&cfg.telegram.token_file).context("Telegram bot token")?;
        if !valid_bot_token(bot_token.expose()) {
            bail!(
                "{}: this is not a bot token from @BotFather (expected 123456:ABC…)",
                cfg.telegram.token_file.display()
            );
        }
        let control_token =
            read_secret_file(&cfg.control.token_file).context("control plane token")?;
        let webhook_secret = match cfg.telegram.mode {
            BotMode::Webhook => {
                let s = read_secret_file(&cfg.telegram.webhook_secret_file)
                    .context("webhook secret")?;
                if !valid_webhook_secret(s.expose()) {
                    bail!(
                        "{}: webhook secret must be 16..256 characters A-Z a-z 0-9 _ -",
                        cfg.telegram.webhook_secret_file.display()
                    );
                }
                Some(s)
            }
            BotMode::Polling => None,
        };
        let cryptobot_token = if cfg.payments.cryptobot.enabled {
            Some(read_secret_file(&cfg.payments.cryptobot.token_file).context("CryptoBot token")?)
        } else {
            None
        };
        Ok(Self {
            bot_token,
            control_token,
            webhook_secret,
            cryptobot_token,
        })
    }
}

/// `123456789:AA…` — digits, a colon, then URL-safe characters.
pub fn valid_bot_token(t: &str) -> bool {
    match t.split_once(':') {
        Some((id, rest)) => {
            !id.is_empty()
                && id.len() <= 20
                && id.bytes().all(|b| b.is_ascii_digit())
                && rest.len() >= 20
                && rest.len() <= 128
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }
        None => false,
    }
}

/// Telegram allows 1..256 characters `A-Z a-z 0-9 _ -`; we require ≥ 16.
pub fn valid_webhook_secret(s: &str) -> bool {
    (16..=256).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Reads a secret from a file that only its owner may access (no group or
/// other permission bits). The value is trimmed; empty files are refused.
/// Errors name the file, never its contents.
pub fn read_secret_file(path: &Path) -> Result<SecretString> {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    let meta = std::fs::metadata(path)
        .with_context(|| format!("secret file {} is missing", path.display()))?;
    if !meta.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "{} is accessible to group/others; run: chmod 600 {}",
            path.display(),
            path.display()
        );
    }
    if meta.len() > MAX_SECRET_FILE {
        bail!("{} is too large for a secret", path.display());
    }
    let mut raw = zeroize::Zeroizing::new(String::new());
    std::fs::File::open(path)
        .and_then(|mut f| f.read_to_string(&mut raw))
        .with_context(|| format!("reading {}", path.display()))?;
    let value = raw.trim();
    if value.is_empty() {
        bail!("{} is empty", path.display());
    }
    if value.chars().any(char::is_control) {
        bail!("{} must contain a single line", path.display());
    }
    Ok(SecretString::new(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const FULL: &str = r#"
listen = "127.0.0.1:8090"
public_url = "https://vpn.example.com/"
database = "/var/lib/nyqorix-portal/portal.db"
data_dir = "/var/lib/nyqorix-portal"
trust_proxy = true
currency = "RUB"

[control]
url = "http://127.0.0.1:7800"
token_file = "/etc/nyqorix/portal/control.token"

[telegram]
token_file = "/etc/nyqorix/portal/bot.token"
mode = "polling"
webhook_secret_file = "/etc/nyqorix/portal/webhook.secret"
api_base = "https://api.telegram.org"
owners = [123456789]

[payments.stars]
enabled = true

[payments.cryptobot]
enabled = false
token_file = "/etc/nyqorix/portal/cryptobot.token"
api_base = "https://pay.crypt.bot/api"
assets = ["USDT", "TON"]
"#;

    #[test]
    fn parses_design_example_and_normalizes() {
        let c = PortalConfig::from_toml(FULL).unwrap();
        assert_eq!(c.public_url, "https://vpn.example.com");
        assert_eq!(c.telegram.owners, vec![123456789]);
        assert!(c.is_owner(123456789));
        assert!(!c.is_owner(1));
        assert!(c.payments.stars.enabled);
        assert!(!c.payments.cryptobot.enabled);
        assert_eq!(c.payments.cryptobot.assets, vec!["USDT", "TON"]);
        assert!(c.secure_cookies());
        assert!(c.has_public_site());
        assert_eq!(
            c.downloads_dir(),
            PathBuf::from("/var/lib/nyqorix-portal/downloads")
        );
    }

    #[test]
    fn defaults_for_minimal_file() {
        let c = PortalConfig::from_toml("").unwrap();
        assert_eq!(c.listen, default_listen());
        assert!(c.public_url.is_empty());
        assert!(!c.has_public_site());
        assert_eq!(c.telegram.mode, BotMode::Polling);
        assert_eq!(c.telegram.api_base, "https://api.telegram.org");
        assert_eq!(c.control.url, "http://127.0.0.1:7800");
        assert_eq!(c.currency, "RUB");
        assert!(c.trust_proxy);
    }

    #[test]
    fn rejects_bad_configs() {
        for bad in [
            "unknown_key = 1",
            "[telegram]\nmode = \"webhook\"",
            "public_url = \"http://x.example\"\n[telegram]\nmode = \"webhook\"",
            "public_url = \"ftp://x\"",
            "public_url = \"https://x.example/portal\"",
            "currency = \"USD\"",
            "[control]\nurl = \"127.0.0.1:7800\"",
            "[telegram]\nowners = [0]",
            "[telegram]\nusername = \"bad name\"",
            "[telegram]\nmode = \"carrier-pigeon\"",
            "[payments.cryptobot]\nenabled = true\nassets = []",
            "[payments.cryptobot]\nenabled = true\nassets = [\"usdt\"]",
            "[payments.stars]\nenabled = true\nextra = 1",
        ] {
            assert!(PortalConfig::from_toml(bad).is_err(), "accepted: {bad}");
        }
        let ok = PortalConfig::from_toml(
            "public_url = \"https://vpn.example.com\"\n[telegram]\nmode = \"webhook\"\nusername = \"@Nyqorix_vpn_bot\"",
        )
        .unwrap();
        assert_eq!(ok.telegram.username.as_deref(), Some("Nyqorix_vpn_bot"));
    }

    #[test]
    fn secret_files_need_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bot.token");
        std::fs::write(&p, "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        let e = read_secret_file(&p).unwrap_err().to_string();
        assert!(e.contains("chmod 600"), "{e}");
        assert!(
            !e.contains("AAAA"),
            "error must not contain the secret: {e}"
        );
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let s = read_secret_file(&p).unwrap();
        assert_eq!(s.expose(), "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert!(!format!("{s:?}").contains("AAAA"));

        let empty = dir.path().join("empty");
        std::fs::write(&empty, "  \n").unwrap();
        std::fs::set_permissions(&empty, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_secret_file(&empty).is_err());
        assert!(read_secret_file(&dir.path().join("missing")).is_err());
        assert!(read_secret_file(dir.path()).is_err());
    }

    #[test]
    fn loads_all_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let w = |name: &str, v: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, v).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
            p
        };
        let mut c = PortalConfig::from_toml(
            "public_url = \"https://vpn.example.com\"\n[telegram]\nmode = \"webhook\"\n[payments.cryptobot]\nenabled = true",
        )
        .unwrap();
        c.telegram.token_file = w("bot", "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        c.control.token_file = w("control", "c".repeat(64).as_str());
        c.telegram.webhook_secret_file = w("wh", "short");
        c.payments.cryptobot.token_file = w("cb", "12345:AAAAAAAA");
        assert!(Secrets::load(&c).is_err(), "short webhook secret refused");
        c.telegram.webhook_secret_file = w("wh", &"s".repeat(32));
        let s = Secrets::load(&c).unwrap();
        assert_eq!(s.control_token.expose().len(), 64);
        assert!(s.webhook_secret.is_some());
        assert_eq!(s.cryptobot_token.unwrap().expose(), "12345:AAAAAAAA");
        c.telegram.token_file = w("bot", "not a token");
        assert!(Secrets::load(&c).is_err());
    }

    #[test]
    fn token_shapes() {
        assert!(valid_bot_token(
            "123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw"
        ));
        assert!(!valid_bot_token("AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw"));
        assert!(!valid_bot_token("12:short"));
        assert!(!valid_bot_token("12:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw/x"));
        assert!(valid_webhook_secret(&"a".repeat(16)));
        assert!(!valid_webhook_secret("a b c d e f g h i j k"));
    }
}

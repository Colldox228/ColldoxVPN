//! [`TestApp`]: a complete portal for tests — temporary database, manual
//! clock, [`MockTelegram`], [`FakeControlPlane`] (or any control plane) and
//! optionally [`MockCryptoBot`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tempfile::TempDir;

use super::{FakeControlPlane, MockCryptoBot, MockTelegram, MOCK_BOT_TOKEN, MOCK_BOT_USERNAME};
use crate::app::{AppState, PortalApp};
use crate::config::{BotMode, PortalConfig, Secrets};
use crate::control::ControlPlane;
use crate::db::Db;
use crate::domain::{
    AmountCheck, Clock, PaidOutcome, Portal, PortalResult, Provider, PurchaseOutcome, TgUser, User,
};
use crate::money::Money;
use crate::scheduler::TickReport;
use crate::util::SecretString;

/// Owner (full admin rights) of every [`TestApp`] unless changed.
pub const OWNER_TG_ID: i64 = 100;
/// Token of the control plane in test configurations.
pub const CONTROL_TOKEN: &str = "test-control-token-0123456789abcdef0123456789abcdef";
/// `secret_token` of the webhook in webhook-mode test apps.
pub const WEBHOOK_SECRET: &str = "test-webhook-secret-0123456789";
/// Start of the manual clock: 2026-10-01 00:00:00 UTC.
pub const TEST_START: i64 = 1_790_812_800;

/// A configuration for tests: everything under `dir`, the given API bases.
pub fn test_config(dir: &Path, telegram_api: &str, cryptobot_api: Option<&str>) -> PortalConfig {
    let mut c = PortalConfig::from_toml("").expect("defaults are valid");
    c.database = dir.join("portal.db");
    c.data_dir = dir.to_path_buf();
    c.telegram.api_base = telegram_api.trim_end_matches('/').to_string();
    c.telegram.owners = vec![OWNER_TG_ID];
    c.telegram.username = Some(MOCK_BOT_USERNAME.into());
    c.telegram.token_file = dir.join("bot.token");
    c.telegram.webhook_secret_file = dir.join("webhook.secret");
    c.control.token_file = dir.join("control.token");
    c.payments.cryptobot.token_file = dir.join("cryptobot.token");
    if let Some(cb) = cryptobot_api {
        c.payments.cryptobot.enabled = true;
        c.payments.cryptobot.api_base = cb.trim_end_matches('/').to_string();
    }
    c
}

/// Secrets matching [`test_config`] and the mocks.
pub fn test_secrets(config: &PortalConfig) -> Secrets {
    Secrets {
        bot_token: SecretString::new(MOCK_BOT_TOKEN),
        control_token: SecretString::new(CONTROL_TOKEN),
        webhook_secret: (config.telegram.mode == BotMode::Webhook)
            .then(|| SecretString::new(WEBHOOK_SECRET)),
        cryptobot_token: config
            .payments
            .cryptobot
            .enabled
            .then(|| SecretString::new(super::MOCK_CRYPTOBOT_TOKEN)),
    }
}

/// Writes the secret files of `config` (mode 0600), as `install.sh` would,
/// so [`PortalApp::from_config`] can read them.
pub fn write_secret_files(config: &PortalConfig) -> std::io::Result<Vec<PathBuf>> {
    use std::os::unix::fs::OpenOptionsExt;
    let s = test_secrets(config);
    let mut files = vec![
        (
            &config.telegram.token_file,
            s.bot_token.expose().to_string(),
        ),
        (
            &config.control.token_file,
            s.control_token.expose().to_string(),
        ),
    ];
    if let Some(w) = &s.webhook_secret {
        files.push((&config.telegram.webhook_secret_file, w.expose().to_string()));
    }
    if let Some(c) = &s.cryptobot_token {
        files.push((
            &config.payments.cryptobot.token_file,
            c.expose().to_string(),
        ));
    }
    let mut out = vec![];
    for (path, value) in files {
        let _ = std::fs::remove_file(path);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        std::io::Write::write_all(&mut f, format!("{value}\n").as_bytes())?;
        out.push(path.clone());
    }
    Ok(out)
}

/// Last-minute change of the configuration ([`TestAppBuilder::configure`]).
type ConfigHook = Box<dyn FnOnce(&mut PortalConfig) + Send>;

/// Builder of a [`TestApp`].
pub struct TestAppBuilder {
    owners: Vec<i64>,
    public_url: String,
    webhook: bool,
    cryptobot: bool,
    stars: bool,
    control: Option<Arc<dyn ControlPlane>>,
    start: i64,
    configure: Option<ConfigHook>,
}

impl Default for TestAppBuilder {
    fn default() -> Self {
        Self {
            owners: vec![OWNER_TG_ID],
            public_url: String::new(),
            webhook: false,
            cryptobot: false,
            stars: true,
            control: None,
            start: TEST_START,
            configure: None,
        }
    }
}

impl TestAppBuilder {
    pub fn owners(mut self, owners: &[i64]) -> Self {
        self.owners = owners.to_vec();
        self
    }

    /// e.g. `https://vpn.example.com` (enables the public site).
    pub fn public_url(mut self, url: &str) -> Self {
        self.public_url = url.into();
        self
    }

    /// Bot in webhook mode (needs an https `public_url`; one is set if
    /// missing).
    pub fn webhook(mut self, on: bool) -> Self {
        self.webhook = on;
        self
    }

    /// Enables CryptoBot against a [`MockCryptoBot`].
    pub fn cryptobot(mut self, on: bool) -> Self {
        self.cryptobot = on;
        self
    }

    pub fn stars(mut self, on: bool) -> Self {
        self.stars = on;
        self
    }

    /// Uses this control plane instead of a [`FakeControlPlane`] (e.g. a
    /// real in-process one); [`TestApp::fake`] then panics.
    pub fn control(mut self, cp: Arc<dyn ControlPlane>) -> Self {
        self.control = Some(cp);
        self
    }

    /// Start of the manual clock (default [`TEST_START`]).
    pub fn start_at(mut self, ts: i64) -> Self {
        self.start = ts;
        self
    }

    /// Last word on the configuration before the app is built.
    pub fn configure(mut self, f: impl FnOnce(&mut PortalConfig) + Send + 'static) -> Self {
        self.configure = Some(Box::new(f));
        self
    }

    pub async fn build(self) -> TestApp {
        let dir = tempfile::tempdir().expect("temporary directory");
        let telegram = MockTelegram::start().await;
        let cryptobot = if self.cryptobot {
            Some(MockCryptoBot::start(super::MOCK_CRYPTOBOT_TOKEN).await)
        } else {
            None
        };
        let mut config = test_config(
            dir.path(),
            &telegram.api_base(),
            cryptobot.as_ref().map(|c| c.api_base()).as_deref(),
        );
        config.telegram.owners = self.owners;
        config.public_url = self.public_url;
        config.payments.stars.enabled = self.stars;
        if self.webhook {
            config.telegram.mode = BotMode::Webhook;
            if !config.public_url.starts_with("https://") {
                config.public_url = "https://vpn.example.com".into();
            }
        }
        if let Some(f) = self.configure {
            f(&mut config);
        }
        config.validate().expect("test configuration is valid");
        let fake = match &self.control {
            Some(_) => None,
            None => Some(Arc::new(FakeControlPlane::new())),
        };
        let control: Arc<dyn ControlPlane> = match (&self.control, &fake) {
            (Some(c), _) => c.clone(),
            (None, Some(f)) => f.clone(),
            (None, None) => unreachable!("one of them is set"),
        };
        let clock = Clock::manual(self.start);
        let db = Db::open(&config.database).expect("test database");
        let secrets = test_secrets(&config);
        let app = PortalApp::build(
            config,
            secrets,
            db,
            control,
            clock.clone(),
            MOCK_BOT_USERNAME.into(),
        );
        TestApp {
            app,
            telegram,
            cryptobot,
            fake,
            clock,
            dir,
        }
    }
}

/// A complete portal for tests. Dropping it stops the mocks and removes
/// the temporary directory.
pub struct TestApp {
    pub app: AppState,
    pub telegram: MockTelegram,
    pub cryptobot: Option<MockCryptoBot>,
    /// `None` when built with [`TestAppBuilder::control`].
    pub fake: Option<Arc<FakeControlPlane>>,
    pub clock: Clock,
    pub dir: TempDir,
}

impl std::fmt::Debug for TestApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestApp")
            .field("dir", &self.dir.path())
            .finish_non_exhaustive()
    }
}

impl TestApp {
    pub fn builder() -> TestAppBuilder {
        TestAppBuilder::default()
    }

    /// Default app: polling bot, Stars on, CryptoBot off, fake control plane.
    pub async fn start() -> Self {
        Self::builder().build().await
    }

    pub fn portal(&self) -> &Portal {
        &self.app.portal
    }

    /// The fake control plane (panics for apps built with another one).
    pub fn fake(&self) -> &FakeControlPlane {
        self.fake
            .as_deref()
            .expect("this TestApp uses a custom control plane")
    }

    pub fn now(&self) -> i64 {
        self.clock.now()
    }

    pub fn advance(&self, secs: i64) {
        self.clock.advance(secs);
    }

    /// One scheduler pass at the current (manual) time.
    pub async fn tick(&self) -> TickReport {
        crate::scheduler::tick(self.portal(), self.now()).await
    }

    /// Registers (or refreshes) a Telegram user.
    pub async fn user(&self, tg_id: i64, first_name: &str) -> User {
        self.user_with_start(tg_id, first_name, None).await
    }

    /// Registers a user who came with a `/start` parameter (`ref_<code>`).
    pub async fn user_with_start(&self, tg_id: i64, first_name: &str, start: Option<&str>) -> User {
        let tg = TgUser {
            id: tg_id,
            username: Some(format!("user{tg_id}")),
            first_name: first_name.into(),
            last_name: None,
        };
        self.portal()
            .upsert_tg_user(&tg, start)
            .await
            .expect("user registered")
            .0
    }

    /// The first configured owner, registered.
    pub async fn owner(&self) -> User {
        let id = *self
            .app
            .config
            .telegram
            .owners
            .first()
            .expect("the test app has an owner");
        self.user(id, "Владелец").await
    }

    /// A Stars top-up paid as Telegram would report it (with bonuses).
    pub async fn topup_stars(&self, user_id: i64, amount: Money) -> PortalResult<PaidOutcome> {
        let p = self
            .portal()
            .create_topup(user_id, amount, Provider::Stars)
            .await?;
        let stars = p.stars.expect("stars payment");
        self.portal()
            .mark_paid(
                Provider::Stars,
                &p.id,
                &format!("charge-{}", p.id),
                AmountCheck::Stars {
                    currency: "XTR".into(),
                    total_amount: stars,
                },
            )
            .await
    }

    /// Credits money by an owner's manual adjustment (no bonuses).
    pub async fn credit(&self, user_id: i64, amount: Money) -> Money {
        let owner = self.owner().await;
        self.portal()
            .admin_adjust_balance(&owner, user_id, amount, "тест")
            .await
            .expect("balance adjusted")
    }

    /// Credits the price and buys `plan` for `months`.
    pub async fn subscribe(&self, user_id: i64, plan: &str, months: u32) -> PurchaseOutcome {
        let q = self
            .portal()
            .quote_buy(user_id, plan, months)
            .await
            .expect("quote");
        if !q.affordable() {
            self.credit(user_id, q.missing()).await;
        }
        self.portal()
            .buy(user_id, plan, months)
            .await
            .expect("purchase")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn from_config_reads_secret_files_and_asks_get_me() {
        let telegram = MockTelegram::start().await;
        let cb = MockCryptoBot::start(super::super::MOCK_CRYPTOBOT_TOKEN).await;
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config(dir.path(), &telegram.api_base(), Some(&cb.api_base()));
        config.public_url = "https://vpn.example.com".into();
        config.telegram.mode = BotMode::Webhook;
        config.telegram.username = None;
        // Missing secret files → a clear error naming the file.
        let e = PortalApp::from_config(config.clone()).await.unwrap_err();
        assert!(format!("{e:#}").contains("bot.token"), "{e:#}");
        let written = write_secret_files(&config).unwrap();
        assert_eq!(written.len(), 4);
        let app = PortalApp::from_config(config.clone()).await.unwrap();
        assert_eq!(app.bot_username, MOCK_BOT_USERNAME, "from getMe");
        assert!(app.cryptobot.is_some());
        assert!(app.verify_webhook_secret(WEBHOOK_SECRET));
        assert!(!app.verify_webhook_secret("wrong"));
        assert_eq!(telegram.call_count("getMe"), 1);
        assert!(!format!("{app:?}").contains(MOCK_BOT_TOKEN));
        // The database was created and migrated.
        assert_eq!(
            app.portal.db().schema_version().unwrap(),
            crate::db::SCHEMA_VERSION
        );

        // Telegram unreachable: the configured username is used instead.
        drop(app);
        let mut c2 = config.clone();
        c2.telegram.api_base = "http://127.0.0.1:9".into();
        assert!(
            PortalApp::from_config(c2.clone()).await.is_err(),
            "no username to fall back to"
        );
        c2.telegram.username = Some("Fallback_bot".into());
        let app = PortalApp::from_config(c2).await.unwrap();
        assert_eq!(app.bot_username, "Fallback_bot");
        assert_eq!(
            app.bot_link("login"),
            "https://t.me/Fallback_bot?start=login"
        );
    }

    #[tokio::test]
    async fn builder_variants() {
        let t = TestApp::builder()
            .webhook(true)
            .cryptobot(true)
            .owners(&[1, 2])
            .configure(|c| c.trust_proxy = false)
            .build()
            .await;
        assert_eq!(t.app.public_url(), "https://vpn.example.com");
        assert!(t.app.webhook_secret.is_some());
        assert!(t.app.cryptobot.is_some());
        assert!(!t.app.config.trust_proxy);
        assert_eq!(t.owner().await.tg_id, 1);
        assert_eq!(t.now(), TEST_START);
        t.advance(10);
        assert_eq!(t.portal().now(), TEST_START + 10);
    }
}

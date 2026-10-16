//! Update dispatch (design §8): commands, text input, button presses,
//! `pre_checkout_query`, `successful_payment`, `my_chat_member`.
//!
//! Every user-facing update passes the same gate: rate limit (30 actions
//! per minute), registration/refresh of the user, block check, maintenance
//! mode (administrators pass). Payment updates skip the gate: Telegram
//! needs an answer to `pre_checkout_query` within seconds, and money that
//! was paid is always credited.

use nyqorix_portal_core::domain::{
    AccountOverview, AmountCheck, LoginPurpose, PortalError, Provider, PurchaseOutcome, Quote,
    Settings, TgUser, User,
};
use nyqorix_portal_core::payments::stars;
use nyqorix_portal_core::telegram::{
    CallbackQuery, ChatMemberUpdated, Message, PreCheckoutQuery, SendOptions, TelegramError, Update,
};
use nyqorix_portal_core::Money;

use crate::callback::{Callback, Section, TopupMethod};
use crate::delivery::local_apk;
use crate::runtime::{Awaiting, Bot, Rate};
use crate::screens::{self, ApkSource, Methods, Screen};
use crate::texts::{self, esc};
use crate::BotError;

type R = Result<(), BotError>;

/// Where a gate refusal is shown.
#[derive(Clone, Copy)]
enum Origin<'a> {
    Message,
    Callback(&'a str),
}

/// A user who passed the gate.
struct Ctx {
    chat: i64,
    user: User,
    created: bool,
    settings: Settings,
}

/// `/command@bot args` → (`command`, `args`).
pub fn parse_command(text: &str) -> Option<(String, String)> {
    let t = text.trim();
    let rest = t.strip_prefix('/')?;
    let (cmd, args) = match rest.split_once(char::is_whitespace) {
        Some((c, a)) => (c, a.trim()),
        None => (rest, ""),
    };
    let cmd = cmd.split('@').next().unwrap_or("").to_ascii_lowercase();
    if cmd.is_empty() || !cmd.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some((cmd, args.to_string()))
}

/// One-time login link of the site: `<base>/auth/link?t=<token>`. The
/// token's purpose (`lk` or `admin`, see `create_login_token`) decides
/// which session the site opens.
pub fn login_link(base: &str, token: &str) -> String {
    format!(
        "{}/auth/link?t={}",
        base.trim_end_matches('/'),
        nyqorix_portal_core::util::percent_encode(token)
    )
}

impl Bot {
    /// Handles one update completely (replies included). Errors are logged,
    /// never returned: one bad update must not stop the bot.
    pub async fn handle_update(&self, u: Update) {
        let update_id = u.update_id;
        let from = u.from_user().map(|f| f.id);
        let res = if let Some(q) = u.pre_checkout_query {
            self.on_pre_checkout(q).await
        } else if let Some(m) = u.my_chat_member {
            self.on_chat_member(m).await
        } else if let Some(m) = u.message {
            if m.successful_payment.is_some() {
                self.on_successful_payment(m).await
            } else {
                let _g = self.inner.locks.lock(from.unwrap_or(0)).await;
                self.on_message(m).await
            }
        } else if let Some(c) = u.callback_query {
            let _g = self.inner.locks.lock(c.from.id).await;
            self.on_callback(c).await
        } else {
            Ok(())
        };
        if let Err(e) = res {
            if matches!(e, BotError::Telegram(TelegramError::BotBlocked)) {
                if let Some(tg_id) = from {
                    self.mark_bot_blocked(tg_id).await;
                }
                return;
            }
            tracing::warn!(update_id, code = e.code(), error = %e, "update handling failed");
        }
    }

    async fn mark_bot_blocked(&self, tg_id: i64) {
        let portal = &self.app().portal;
        if let Ok(u) = portal.user_by_tg(tg_id).await {
            if let Err(e) = portal.set_bot_blocked(u.id, true).await {
                tracing::warn!(code = e.code(), "could not mark bot_blocked");
            }
        }
    }

    // ---- gate ----------------------------------------------------------------

    /// Shows a refusal: a message, or an alert on the pressed button.
    async fn refuse(&self, origin: Origin<'_>, chat: i64, html: &str, plain: &str) -> R {
        let tg = &self.app().telegram;
        match origin {
            Origin::Message => {
                tg.send_message(chat, html, &SendOptions::default()).await?;
            }
            Origin::Callback(id) => {
                let text = nyqorix_portal_core::util::truncate_chars(plain, 200);
                let _ = tg.answer_callback_query(id, Some(&text), true).await;
            }
        }
        Ok(())
    }

    async fn enter(
        &self,
        from: &nyqorix_portal_core::telegram::User,
        chat: i64,
        start: Option<&str>,
        origin: Origin<'_>,
    ) -> Result<Option<Ctx>, BotError> {
        if from.is_bot {
            return Ok(None);
        }
        if let Rate::Limited { warn } = self.inner.limiter.check(from.id) {
            match origin {
                Origin::Callback(_) => {
                    self.refuse(origin, chat, texts::RATE_LIMITED, texts::RATE_LIMITED)
                        .await?
                }
                Origin::Message if warn => {
                    self.refuse(origin, chat, texts::RATE_LIMITED, texts::RATE_LIMITED)
                        .await?
                }
                Origin::Message => {}
            }
            return Ok(None);
        }
        let portal = &self.app().portal;
        let (user, created) = match portal.upsert_tg_user(&TgUser::from(from), start).await {
            Ok(v) => v,
            Err(PortalError::RegistrationClosed) => {
                self.refuse(
                    origin,
                    chat,
                    texts::REGISTRATION_CLOSED,
                    texts::REGISTRATION_CLOSED,
                )
                .await?;
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let settings = portal.settings().await?;
        if user.blocked {
            let html = texts::blocked_text(&user, &settings);
            let support = settings.support_contact.trim();
            let plain = if support.is_empty() {
                "⛔ Ваш аккаунт заблокирован.".to_string()
            } else {
                format!("⛔ Ваш аккаунт заблокирован. Если это ошибка — напишите в поддержку: {support}")
            };
            self.refuse(origin, chat, &html, &plain).await?;
            return Ok(None);
        }
        if settings.maintenance && !portal.is_admin(&user) {
            self.refuse(
                origin,
                chat,
                &texts::maintenance_text(&settings),
                &texts::maintenance_alert(&settings),
            )
            .await?;
            return Ok(None);
        }
        Ok(Some(Ctx {
            chat,
            user,
            created,
            settings,
        }))
    }

    // ---- output ----------------------------------------------------------------

    /// Edits the menu message in place, or sends a new one (no message to
    /// edit, or it can no longer be edited).
    async fn show(&self, chat: i64, edit: Option<i64>, sc: &Screen) -> R {
        let tg = &self.app().telegram;
        if let Some(mid) = edit {
            match tg
                .edit_message_text(chat, mid, &sc.text, Some(&sc.keyboard))
                .await
            {
                Ok(()) => return Ok(()),
                Err(e @ (TelegramError::BotBlocked | TelegramError::RetryAfter(_))) => {
                    return Err(e.into())
                }
                Err(e) => {
                    tracing::debug!(error = %e, "menu message not editable; sending a new one")
                }
            }
        }
        let opts = if sc.keyboard.inline_keyboard.is_empty() {
            SendOptions::default()
        } else {
            SendOptions::markup(sc.keyboard.clone())
        };
        tg.send_message(chat, &sc.text, &opts).await?;
        Ok(())
    }

    /// One-time login link for a URL button (`None` without a public site).
    async fn login_url(
        &self,
        user: &User,
        purpose: LoginPurpose,
    ) -> Result<Option<String>, BotError> {
        let base = self.app().public_url();
        if base.is_empty() {
            return Ok(None);
        }
        let token = self
            .app()
            .portal
            .create_login_token(user.id, purpose)
            .await?;
        Ok(Some(login_link(base, &token)))
    }

    // ---- screens with data -------------------------------------------------------

    async fn main_screen(&self, ctx: &Ctx, welcome: bool) -> Result<Screen, BotError> {
        let o = self.app().portal.account_overview(ctx.user.id).await?;
        let cabinet = self.login_url(&ctx.user, LoginPurpose::Lk).await?;
        Ok(screens::main_menu(
            &o,
            &ctx.settings,
            cabinet.as_deref(),
            welcome,
        ))
    }

    async fn overview(&self, ctx: &Ctx) -> Result<AccountOverview, BotError> {
        Ok(self.app().portal.account_overview(ctx.user.id).await?)
    }

    async fn sub_screen(&self, ctx: &Ctx) -> Result<Screen, BotError> {
        let o = self.overview(ctx).await?;
        let plans = self.app().portal.active_plans().await?;
        Ok(screens::subscription(&o, &plans, &ctx.settings))
    }

    fn methods(&self) -> Methods {
        let cfg = &self.app().config.payments;
        Methods {
            stars: cfg.stars.enabled,
            cryptobot: cfg.cryptobot.enabled && self.app().cryptobot.is_some(),
            crypto_assets: cfg.cryptobot.assets.clone(),
        }
    }

    fn apk_source(&self, s: &Settings) -> ApkSource {
        if local_apk(&self.app().config.downloads_dir(), s).is_some() {
            ApkSource::File
        } else if s.app_external_url.trim().starts_with("https://") {
            ApkSource::Link(s.app_external_url.trim().to_string())
        } else if self.app().config.has_public_site() && !s.app_file.trim().is_empty() {
            // The file is on the site (e.g. larger than Telegram allows).
            ApkSource::Link(self.download_page().unwrap_or_default())
        } else {
            ApkSource::None
        }
    }

    fn download_page(&self) -> Option<String> {
        let base = self.app().public_url();
        (!base.is_empty()).then(|| format!("{}/download", base.trim_end_matches('/')))
    }

    async fn referral_screen(&self, ctx: &Ctx) -> Result<Screen, BotError> {
        let st = self.app().portal.referral_stats(ctx.user.id).await?;
        let bot_link = nyqorix_portal_core::domain::referrals::bot_referral_link(
            &self.app().bot_username,
            &st.link_code,
        );
        let site_link = nyqorix_portal_core::domain::referrals::site_referral_link(
            self.app().public_url(),
            &st.link_code,
        );
        Ok(screens::referral(&st, &bot_link, &site_link, &ctx.settings))
    }

    async fn section(&self, ctx: &Ctx, s: Section) -> Result<Screen, BotError> {
        Ok(match s {
            Section::Main => self.main_screen(ctx, false).await?,
            Section::Topup => screens::topup(ctx.user.balance, &ctx.settings),
            Section::Sub => self.sub_screen(ctx).await?,
            Section::Devices => screens::devices(&self.overview(ctx).await?),
            Section::Referral => self.referral_screen(ctx).await?,
            Section::App => {
                let src = self.apk_source(&ctx.settings);
                // No second button to the same page.
                let page = self
                    .download_page()
                    .filter(|p| src != ApkSource::Link(p.clone()));
                screens::app(&ctx.settings, &src, page.as_deref())
            }
            Section::Help => screens::help(&ctx.settings),
        })
    }

    /// A domain error as a screen with a sensible way on.
    async fn error_screen(&self, e: &PortalError, back: Callback) -> Screen {
        match e {
            PortalError::NoActiveSubscription => screens::need_subscription(&e.user_message()),
            PortalError::DeviceLimit { .. } => {
                screens::device_limit(&e.user_message(), self.can_upgrade_devices().await)
            }
            PortalError::InsufficientFunds { .. } => screens::Screen::new(
                format!("⚠️ {}", esc(&e.user_message())),
                vec![
                    vec![screens::btn("💳 Пополнить", Callback::Menu(Section::Topup))],
                    vec![screens::btn("« Назад", back)],
                ],
            ),
            _ => screens::error(&e.user_message(), back),
        }
    }

    async fn can_upgrade_devices(&self) -> bool {
        // Any plan on sale with more devices than the smallest one.
        match self.app().portal.active_plans().await {
            Ok(p) => {
                let min = p.iter().map(|p| p.devices).min().unwrap_or(0);
                p.iter().any(|p| p.devices > min)
            }
            Err(_) => false,
        }
    }

    // ---- messages ----------------------------------------------------------------

    async fn on_message(&self, m: Message) -> R {
        if !m.chat.is_private() {
            return Ok(());
        }
        let Some(from) = m.from.as_ref() else {
            return Ok(());
        };
        let chat = m.chat.id;
        let text = m.text.as_deref().unwrap_or("").trim().to_string();
        let command = parse_command(&text);
        let start = match &command {
            Some((c, a)) if c == "start" && !a.is_empty() => Some(a.as_str()),
            _ => None,
        };
        let Some(ctx) = self.enter(from, chat, start, Origin::Message).await? else {
            return Ok(());
        };
        if let Some((cmd, arg)) = command {
            self.clear_awaiting(from.id);
            return self.on_command(&ctx, &cmd, &arg).await;
        }
        if !text.is_empty() {
            if let Some(a) = self.awaiting(from.id) {
                return self.on_input(&ctx, a, &text).await;
            }
        }
        let sc = self.main_screen(&ctx, ctx.created).await?;
        self.show(chat, None, &sc).await
    }

    async fn on_command(&self, ctx: &Ctx, cmd: &str, arg: &str) -> R {
        let s = &ctx.settings;
        let portal = &self.app().portal;
        let sc = match cmd {
            "start" => match arg {
                "login" => self.cabinet_screen(ctx).await?,
                "admin" if portal.is_admin(&ctx.user) => self.admin_screen(ctx).await?,
                _ => self.main_screen(ctx, ctx.created).await?,
            },
            "menu" => self.main_screen(ctx, false).await?,
            "balance" => screens::topup(ctx.user.balance, s),
            "sub" => self.section(ctx, Section::Sub).await?,
            "devices" => self.section(ctx, Section::Devices).await?,
            "ref" => self.section(ctx, Section::Referral).await?,
            "app" => self.section(ctx, Section::App).await?,
            "help" => screens::help(s),
            "cabinet" => self.cabinet_screen(ctx).await?,
            "terms" => screens::info_text("Условия использования", &s.terms_text, s),
            "paysupport" => screens::info_text("Вопросы по оплате", &s.paysupport_text, s),
            "admin" if portal.is_admin(&ctx.user) => self.admin_screen(ctx).await?,
            _ => self.main_screen(ctx, false).await?,
        };
        self.show(ctx.chat, None, &sc).await
    }

    async fn cabinet_screen(&self, ctx: &Ctx) -> Result<Screen, BotError> {
        let url = self.login_url(&ctx.user, LoginPurpose::Lk).await?;
        Ok(screens::cabinet(url.as_deref()))
    }

    async fn admin_screen(&self, ctx: &Ctx) -> Result<Screen, BotError> {
        let cfg = &self.app().config;
        if cfg.has_public_site() {
            let url = self.login_url(&ctx.user, LoginPurpose::Admin).await?;
            return Ok(screens::admin_login(url.as_deref(), "", 0));
        }
        let token = self
            .app()
            .portal
            .create_login_token(ctx.user.id, LoginPurpose::Admin)
            .await?;
        let port = cfg.listen.port();
        let local = login_link(&format!("http://127.0.0.1:{port}"), &token);
        Ok(screens::admin_login(None, &local, port))
    }

    /// The text answers a question the bot asked (amount, device name).
    async fn on_input(&self, ctx: &Ctx, a: Awaiting, text: &str) -> R {
        let s = &ctx.settings;
        let tg_id = ctx.user.tg_id;
        match a {
            Awaiting::TopupAmount => {
                let amount = match Money::parse_user(text) {
                    Ok(a) => a,
                    Err(e) => {
                        let sc = screens::topup_custom_invalid(&e.to_string(), s);
                        return self.show(ctx.chat, None, &sc).await;
                    }
                };
                if amount < s.topup_min() || amount > s.topup_max() {
                    let sc = screens::topup_custom_invalid("Такую сумму пополнить нельзя.", s);
                    return self.show(ctx.chat, None, &sc).await;
                }
                self.clear_awaiting(tg_id);
                let sc = screens::topup_methods(amount, &self.methods(), s);
                self.show(ctx.chat, None, &sc).await
            }
            Awaiting::RenameDevice(id) => {
                match self
                    .app()
                    .portal
                    .rename_device(ctx.user.id, &id, text)
                    .await
                {
                    Ok(()) => {
                        self.clear_awaiting(tg_id);
                        let sc = match self.find_device(ctx, &id).await? {
                            Some(d) => screens::device(&d, s).with_notice("✅ Имя изменено."),
                            None => screens::devices(&self.overview(ctx).await?),
                        };
                        self.show(ctx.chat, None, &sc).await
                    }
                    Err(PortalError::InvalidInput(msg)) => {
                        let sc = screens::rename_invalid(&msg, &id);
                        self.show(ctx.chat, None, &sc).await
                    }
                    Err(e) => {
                        self.clear_awaiting(tg_id);
                        let sc = self
                            .error_screen(&e, Callback::Menu(Section::Devices))
                            .await;
                        self.show(ctx.chat, None, &sc).await
                    }
                }
            }
        }
    }

    async fn find_device(
        &self,
        ctx: &Ctx,
        id: &str,
    ) -> Result<Option<nyqorix_portal_core::domain::DeviceView>, BotError> {
        Ok(self
            .app()
            .portal
            .list_devices(ctx.user.id)
            .await?
            .into_iter()
            .find(|d| d.id == id))
    }

    // ---- buttons -------------------------------------------------------------------

    async fn on_callback(&self, q: CallbackQuery) -> R {
        let tg = &self.app().telegram;
        let Some(msg) = q.message.as_ref() else {
            let _ = tg.answer_callback_query(&q.id, None, false).await;
            return Ok(());
        };
        if !msg.chat.is_private() {
            let _ = tg.answer_callback_query(&q.id, None, false).await;
            return Ok(());
        }
        let (chat, mid) = (msg.chat.id, msg.message_id);
        let Some(ctx) = self
            .enter(&q.from, chat, None, Origin::Callback(&q.id))
            .await?
        else {
            return Ok(());
        };
        let parsed = q.data.as_deref().and_then(Callback::parse);
        let Some(cb) = parsed else {
            let _ = tg
                .answer_callback_query(&q.id, Some(texts::STALE_BUTTON), false)
                .await;
            let sc = self.main_screen(&ctx, false).await?;
            return self.show(chat, Some(mid), &sc).await;
        };
        // Stop the button's spinner right away; results go to the message.
        let toast = match cb {
            Callback::AppApk => Some("📦 Отправляю файл приложения…"),
            _ => None,
        };
        let _ = tg.answer_callback_query(&q.id, toast, false).await;
        self.clear_awaiting(q.from.id);
        self.route(&ctx, mid, cb).await
    }

    async fn route(&self, ctx: &Ctx, mid: i64, cb: Callback) -> R {
        let portal = &self.app().portal;
        let s = &ctx.settings;
        let chat = ctx.chat;
        let sc = match cb {
            Callback::Menu(section) => self.section(ctx, section).await?,

            // -- top-up
            Callback::TopupAmount(a) => {
                if a < s.topup_min() || a > s.topup_max() {
                    screens::error(
                        &format!(
                            "Сумма пополнения — от {} до {}",
                            s.topup_min(),
                            s.topup_max()
                        ),
                        Callback::Menu(Section::Topup),
                    )
                } else {
                    screens::topup_methods(a, &self.methods(), s)
                }
            }
            Callback::TopupCustom => {
                self.set_awaiting(ctx.user.tg_id, Awaiting::TopupAmount);
                screens::topup_custom_prompt(s)
            }
            Callback::TopupPay(a, method) => match self.topup(ctx, a, method).await {
                Ok(sc) => sc,
                Err(BotError::Portal(e)) => {
                    self.error_screen(&e, Callback::Menu(Section::Topup)).await
                }
                Err(e) => return Err(e),
            },

            // -- subscription
            Callback::Trial => {
                let r = portal.start_trial(ctx.user.id).await;
                self.purchase_screen(ctx, r).await?
            }
            Callback::SubBuy(plan) => self.plan_screen(ctx, &plan).await?,
            Callback::SubQuote(plan, months) => {
                let q = portal.quote_buy(ctx.user.id, &plan, months).await;
                self.quote_screen(ctx, q).await?
            }
            Callback::SubConfirm(plan, months) => {
                match portal.buy(ctx.user.id, &plan, months).await {
                    // The balance changed since the quote: show it again
                    // with the way to top up.
                    Err(PortalError::InsufficientFunds { .. }) => {
                        let q = portal.quote_buy(ctx.user.id, &plan, months).await;
                        self.quote_screen(ctx, q).await?
                    }
                    r => self.purchase_screen(ctx, r).await?,
                }
            }
            Callback::SubUpgradeQuote(plan) => {
                let q = portal.quote_upgrade(ctx.user.id, &plan).await;
                self.quote_screen(ctx, q).await?
            }
            Callback::SubUpgrade(plan) => match portal.upgrade(ctx.user.id, &plan).await {
                Err(PortalError::InsufficientFunds { .. }) => {
                    let q = portal.quote_upgrade(ctx.user.id, &plan).await;
                    self.quote_screen(ctx, q).await?
                }
                r => self.purchase_screen(ctx, r).await?,
            },
            Callback::SubAuto(on) => match portal.set_auto_renew(ctx.user.id, on).await {
                Ok(()) => self.sub_screen(ctx).await?.with_notice(if on {
                    "🔁 Автопродление включено."
                } else {
                    "Автопродление выключено."
                }),
                Err(e) => self.error_screen(&e, Callback::Menu(Section::Sub)).await,
            },

            // -- devices
            Callback::Device(id) => match self.find_device(ctx, &id).await? {
                Some(d) => screens::device(&d, s),
                None => self.device_gone(ctx).await?,
            },
            Callback::DeviceAdd => {
                let o = self.overview(ctx).await?;
                match o.subscription.as_ref().filter(|v| v.active) {
                    None => screens::need_subscription(
                        &PortalError::NoActiveSubscription.user_message(),
                    ),
                    Some(v) if o.devices.len() as u32 >= v.devices_limit => {
                        let e = PortalError::DeviceLimit {
                            limit: v.devices_limit,
                        };
                        let plans = portal.active_plans().await?;
                        screens::device_limit(
                            &e.user_message(),
                            plans.iter().any(|p| p.devices > v.devices_limit),
                        )
                    }
                    Some(_) => screens::device_platforms(),
                }
            }
            Callback::DeviceAddPlatform(platform) => {
                match portal.add_device(ctx.user.id, "", platform).await {
                    Ok(issued) => {
                        self.show(
                            chat,
                            Some(mid),
                            &screens::device_issued(&issued.device, false, s),
                        )
                        .await?;
                        return self.deliver_or_explain(ctx, &issued).await;
                    }
                    Err(e) => {
                        self.error_screen(&e, Callback::Menu(Section::Devices))
                            .await
                    }
                }
            }
            Callback::DeviceReissue(id) => match self.find_device(ctx, &id).await? {
                Some(d) => screens::reissue_confirm(&d),
                None => self.device_gone(ctx).await?,
            },
            Callback::DeviceReissueConfirm(id) => {
                match portal.reissue_device(ctx.user.id, &id).await {
                    Ok(issued) => {
                        self.show(
                            chat,
                            Some(mid),
                            &screens::device_issued(&issued.device, true, s),
                        )
                        .await?;
                        return self.deliver_or_explain(ctx, &issued).await;
                    }
                    Err(PortalError::NotFound) => self.device_gone(ctx).await?,
                    Err(e) => self.error_screen(&e, Callback::Device(id)).await,
                }
            }
            Callback::DeviceRename(id) => match self.find_device(ctx, &id).await? {
                Some(d) => {
                    self.set_awaiting(ctx.user.tg_id, Awaiting::RenameDevice(d.id.clone()));
                    screens::rename_prompt(&d)
                }
                None => self.device_gone(ctx).await?,
            },
            Callback::DeviceDelete(id) => match self.find_device(ctx, &id).await? {
                Some(d) => screens::delete_confirm(&d),
                None => self.device_gone(ctx).await?,
            },
            Callback::DeviceDeleteConfirm(id) => {
                let name = self.find_device(ctx, &id).await?.map(|d| d.name);
                match portal.delete_device(ctx.user.id, &id).await {
                    Ok(()) => {
                        let notice = match name {
                            Some(n) => format!("✅ Устройство «{}» удалено.", esc(&n)),
                            None => "✅ Устройство удалено.".to_string(),
                        };
                        screens::devices(&self.overview(ctx).await?).with_notice(&notice)
                    }
                    Err(PortalError::NotFound) => self.device_gone(ctx).await?,
                    Err(e) => self.error_screen(&e, Callback::Device(id)).await,
                }
            }

            // -- app
            Callback::AppApk => {
                self.spawn_apk(ctx.chat, ctx.settings.clone());
                return Ok(());
            }
        };
        self.show(chat, Some(mid), &sc).await
    }

    async fn device_gone(&self, ctx: &Ctx) -> Result<Screen, BotError> {
        Ok(
            screens::devices(&self.overview(ctx).await?)
                .with_notice("⚠️ Этого устройства уже нет."),
        )
    }

    async fn current_plan_name(&self, ctx: &Ctx) -> Result<Option<String>, BotError> {
        Ok(self
            .app()
            .portal
            .account_overview(ctx.user.id)
            .await?
            .subscription
            .filter(|s| s.active)
            .map(|s| s.plan_name))
    }

    /// A quote (or why there is none) for the confirmation step.
    async fn quote_screen(
        &self,
        ctx: &Ctx,
        q: Result<Quote, PortalError>,
    ) -> Result<Screen, BotError> {
        Ok(match q {
            Ok(q) => {
                let cur = self.current_plan_name(ctx).await?;
                screens::quote(&q, cur.as_deref(), &ctx.settings)
            }
            Err(e) => self.error_screen(&e, Callback::Menu(Section::Sub)).await,
        })
    }

    /// The result of a purchase, renewal, upgrade or trial.
    async fn purchase_screen(
        &self,
        ctx: &Ctx,
        r: Result<PurchaseOutcome, PortalError>,
    ) -> Result<Screen, BotError> {
        Ok(match r {
            Ok(out) => {
                let has = !self
                    .app()
                    .portal
                    .list_devices(ctx.user.id)
                    .await?
                    .is_empty();
                screens::purchase_done(&out, has, &ctx.settings)
            }
            Err(e) => self.error_screen(&e, Callback::Menu(Section::Sub)).await,
        })
    }

    /// `sub:buy:<plan>`: the terms, or — when another plan is active — the
    /// upgrade quote (a higher plan) or the refusal (a lower one).
    async fn plan_screen(&self, ctx: &Ctx, plan_id: &str) -> Result<Screen, BotError> {
        let portal = &self.app().portal;
        let s = &ctx.settings;
        let plan = match portal.plan(plan_id).await {
            Ok(p) => p,
            Err(e) => return Ok(self.error_screen(&e, Callback::Menu(Section::Sub)).await),
        };
        let o = self.overview(ctx).await?;
        if let Some(v) = o.subscription.as_ref().filter(|v| v.active) {
            if v.plan != plan.id {
                // Same rule as the purchase itself: a higher plan is an
                // upgrade for the remaining term.
                return Ok(match portal.quote_buy(ctx.user.id, &plan.id, 1).await {
                    Ok(q) => screens::quote(&q, Some(&v.plan_name), s),
                    Err(e) => self.error_screen(&e, Callback::Menu(Section::Sub)).await,
                });
            }
        } else if !plan.active {
            return Ok(screens::error(
                "Этот тариф больше не продаётся",
                Callback::Menu(Section::Sub),
            ));
        }
        Ok(screens::plan_terms(&plan, &o, s))
    }

    async fn topup(
        &self,
        ctx: &Ctx,
        amount: Money,
        method: TopupMethod,
    ) -> Result<Screen, BotError> {
        let portal = &self.app().portal;
        match method {
            TopupMethod::Stars => {
                let p = portal
                    .create_topup(ctx.user.id, amount, Provider::Stars)
                    .await?;
                let inv = portal.stars_invoice(&p).await?;
                self.app()
                    .telegram
                    .send_invoice(ctx.chat, &inv, None)
                    .await?;
                let n = p.stars.unwrap_or_else(|| {
                    stars::stars_for(amount, ctx.settings.stars_rate_minor.max(1))
                });
                Ok(screens::stars_invoice_sent(amount, n))
            }
            TopupMethod::CryptoBot => {
                let p = portal
                    .create_topup(ctx.user.id, amount, Provider::Cryptobot)
                    .await?;
                Ok(screens::cryptobot_invoice(amount, p.pay_url.as_deref()))
            }
        }
    }

    /// Sends the profile; when that fails the device exists but the user
    /// has no keys — tell them how to get a new profile.
    async fn deliver_or_explain(
        &self,
        ctx: &Ctx,
        issued: &nyqorix_portal_core::domain::IssuedDevice,
    ) -> R {
        match self.deliver_profile(ctx.chat, issued, &ctx.settings).await {
            Ok(()) => Ok(()),
            Err(TelegramError::BotBlocked) => Err(TelegramError::BotBlocked.into()),
            Err(e) => {
                tracing::warn!(error = %e, "profile delivery failed");
                let sc = screens::error(
                    "Не удалось отправить профиль. Откройте устройство и нажмите «Перевыпустить профиль».",
                    Callback::Device(issued.device.id.clone()),
                );
                self.show(ctx.chat, None, &sc).await
            }
        }
    }

    /// The APK upload may take a while: it runs on its own task so other
    /// updates of this user are not held up.
    fn spawn_apk(&self, chat: i64, s: Settings) {
        let bot = self.clone();
        tokio::spawn(async move {
            let src = bot.apk_source(&s);
            let res = match src {
                ApkSource::File => match local_apk(&bot.app().config.downloads_dir(), &s) {
                    Some(apk) => bot.send_apk(chat, &apk, &s).await,
                    None => Ok(()),
                },
                ApkSource::Link(url) => {
                    bot.show(
                        chat,
                        None,
                        &Screen::new(
                            "📥 Скачайте приложение по ссылке:",
                            vec![vec![screens::url_btn("📥 Скачать APK", url)]],
                        ),
                    )
                    .await
                }
                ApkSource::None => {
                    bot.show(
                        chat,
                        None,
                        &screens::error(
                            "Файл приложения пока недоступен. Загляните позже.",
                            Callback::Menu(Section::App),
                        ),
                    )
                    .await
                }
            };
            if let Err(e) = res {
                if matches!(e, BotError::Telegram(TelegramError::BotBlocked)) {
                    bot.mark_bot_blocked(chat).await;
                } else {
                    tracing::warn!(code = e.code(), error = %e, "APK delivery failed");
                }
            }
        });
    }

    // ---- payments ------------------------------------------------------------------

    /// `pre_checkout_query`: the payment exists, is pending, belongs to this
    /// user, the amount and currency match, the user is not blocked.
    async fn on_pre_checkout(&self, q: PreCheckoutQuery) -> R {
        let check = self
            .app()
            .portal
            .stars_precheck(&q.invoice_payload, q.total_amount, &q.currency, q.from.id)
            .await;
        let tg = &self.app().telegram;
        match check {
            Ok(()) => tg.answer_pre_checkout_query(&q.id, true, None).await?,
            Err(e) => {
                tracing::info!(code = e.code(), "pre-checkout refused");
                let reason = nyqorix_portal_core::util::truncate_chars(&e.user_message(), 200);
                tg.answer_pre_checkout_query(&q.id, false, Some(&reason))
                    .await?
            }
        }
        Ok(())
    }

    /// `successful_payment`: credit once (repeated deliveries change
    /// nothing); the notification goes out through the outbox.
    async fn on_successful_payment(&self, m: Message) -> R {
        let Some(sp) = m.successful_payment.as_ref() else {
            return Ok(());
        };
        let res = self
            .app()
            .portal
            .mark_paid(
                Provider::Stars,
                &sp.invoice_payload,
                &sp.telegram_payment_charge_id,
                AmountCheck::Stars {
                    currency: sp.currency.clone(),
                    total_amount: sp.total_amount,
                },
            )
            .await;
        match res {
            Ok(out) => {
                if out.newly_paid {
                    self.wake_outbox();
                }
                Ok(())
            }
            Err(e) => {
                tracing::error!(code = e.code(), error = %e, "Stars payment received but not credited");
                let s = self.app().portal.settings().await?;
                let mut text = String::from("⚠️ Платёж получен, но зачислить его автоматически не удалось. Мы уже видим это и разберёмся.");
                if !s.support_contact.trim().is_empty() {
                    text.push_str(&format!(
                        "\nЕсли баланс не пополнится в течение часа, напишите в поддержку ({}) и укажите код платежа:\n<code>{}</code>",
                        esc(s.support_contact.trim()),
                        esc(&sp.telegram_payment_charge_id)
                    ));
                }
                self.app()
                    .telegram
                    .send_message(m.chat.id, &text, &SendOptions::default())
                    .await?;
                Ok(())
            }
        }
    }

    /// The user blocked (`kicked`) or unblocked the bot in their private chat.
    async fn on_chat_member(&self, m: ChatMemberUpdated) -> R {
        if !m.chat.is_private() {
            return Ok(());
        }
        let blocked = match m.new_chat_member.status.as_str() {
            "kicked" => true,
            "member" => false,
            _ => return Ok(()),
        };
        let portal = &self.app().portal;
        match portal.user_by_tg(m.from.id).await {
            Ok(u) => {
                portal.set_bot_blocked(u.id, blocked).await?;
                Ok(())
            }
            Err(PortalError::NotFound) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(
            parse_command("/start ref_abcd1234"),
            Some(("start".into(), "ref_abcd1234".into()))
        );
        assert_eq!(
            parse_command("/START@Nyqorix_vpn_bot  login "),
            Some(("start".into(), "login".into()))
        );
        assert_eq!(parse_command("/menu"), Some(("menu".into(), String::new())));
        assert_eq!(parse_command("hello"), None);
        assert_eq!(parse_command("/"), None);
        assert_eq!(parse_command("/при вет"), None);
    }

    #[test]
    fn login_links() {
        assert_eq!(
            login_link("https://vpn.example.com/", "abc_-9"),
            "https://vpn.example.com/auth/link?t=abc_-9"
        );
        assert_eq!(
            login_link("http://127.0.0.1:8090", "a+b"),
            "http://127.0.0.1:8090/auth/link?t=a%2Bb"
        );
    }
}

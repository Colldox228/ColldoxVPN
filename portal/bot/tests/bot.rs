//! Bot scenarios against MockTelegram + FakeControlPlane + a temporary
//! database (design §12).

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use nyqorix_common::Profile;
use nyqorix_portal_bot::{run, webhook_router, Bot};
use nyqorix_portal_core::domain::{
    LedgerKind, LoginPurpose, PaymentStatus, Platform, Provider, User,
};
use nyqorix_portal_core::telegram::{self, Update};
use nyqorix_portal_core::testing::{
    callback_update, chat_member_update, post_update, pre_checkout_update,
    successful_payment_update, text_update, tg_user, MockTelegram, TestApp, OWNER_TG_ID,
    WEBHOOK_SECRET,
};
use nyqorix_portal_core::Money;
use serde_json::{json, Value};
use tokio::sync::watch;

/// Message id of the menu message the buttons hang under.
const MENU: i64 = 7;
const WAIT: Duration = Duration::from_secs(10);

struct H {
    t: TestApp,
    bot: Bot,
    seq: AtomicI64,
}

impl H {
    async fn new() -> H {
        Self::with(TestApp::start().await)
    }

    fn with(t: TestApp) -> H {
        let bot = Bot::for_app(&t.app);
        H {
            t,
            bot,
            seq: AtomicI64::new(1000),
        }
    }

    fn next(&self) -> i64 {
        self.seq.fetch_add(1, Ordering::SeqCst)
    }

    fn tg(&self) -> &MockTelegram {
        &self.t.telegram
    }

    async fn feed(&self, mut v: Value) {
        v["update_id"] = json!(self.next());
        let u: Update = serde_json::from_value(v).expect("valid update");
        self.bot.handle_update(u).await;
    }

    async fn say(&self, u: &telegram::User, text: &str) {
        self.feed(text_update(u, self.next(), text)).await
    }

    /// Presses a button under the menu message; returns the query id.
    async fn press(&self, u: &telegram::User, data: &str) -> String {
        let q = format!("q{}", self.next());
        self.feed(callback_update(u, &q, data, MENU)).await;
        q
    }

    /// The last screen the chat saw (sent or edited): text and button data.
    fn last(&self, chat: i64) -> (String, Vec<String>) {
        let c = self
            .tg()
            .calls_to_chat(chat)
            .into_iter()
            .rev()
            .find(|c| c.ok && (c.method == "sendMessage" || c.method == "editMessageText"))
            .expect("the chat got a message");
        (c.text().unwrap_or_default().to_string(), c.button_data())
    }

    fn last_urls(&self, chat: i64) -> Vec<String> {
        let c = self
            .tg()
            .calls_to_chat(chat)
            .into_iter()
            .rev()
            .find(|c| c.ok && (c.method == "sendMessage" || c.method == "editMessageText"))
            .expect("the chat got a message");
        c.buttons()
            .iter()
            .filter_map(|b| b.get("url").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    fn answer_of(&self, query_id: &str) -> Value {
        self.tg()
            .calls_of("answerCallbackQuery")
            .into_iter()
            .rev()
            .find(|c| c.params["callback_query_id"] == query_id)
            .expect("the button was answered")
            .params
    }

    async fn user(&self, tg: &telegram::User) -> User {
        self.t.portal().user_by_tg(tg.id).await.expect("registered")
    }

    /// Registers through `/start` and returns the portal user.
    async fn start(&self, tg: &telegram::User) -> User {
        self.say(tg, "/start").await;
        self.user(tg).await
    }

    async fn settings(&self, patch: Value) {
        let owner = self.t.owner().await;
        let Value::Object(m) = patch else { panic!() };
        self.t
            .portal()
            .admin_update_settings(&owner, &m)
            .await
            .expect("settings");
    }
}

fn shutdown() -> (watch::Sender<bool>, watch::Receiver<bool>) {
    watch::channel(false)
}

// ---- registration and menu --------------------------------------------------

#[tokio::test]
async fn start_with_ref_code_assigns_referrer() {
    let h = H::new().await;
    let referrer = h.start(&tg_user(11, "Анна")).await;
    let newbie = tg_user(12, "Борис");
    h.say(&newbie, &format!("/start ref_{}", referrer.ref_code))
        .await;
    let u = h.user(&newbie).await;
    assert_eq!(u.referrer_id, Some(referrer.id));
    let (text, buttons) = h.last(12);
    assert!(text.starts_with("Добро пожаловать"), "{text}");
    assert!(text.contains("🛡 <b>Nyqorix VPN</b>"));
    assert_eq!(
        buttons,
        ["m:topup", "m:sub", "m:dev", "m:ref", "m:app", "m:help"]
    );
    // A later /start with another code changes nothing; no welcome again.
    let other = h.start(&tg_user(13, "Вера")).await;
    h.say(&newbie, &format!("/start ref_{}", other.ref_code))
        .await;
    assert_eq!(h.user(&newbie).await.referrer_id, Some(referrer.id));
    assert!(!h.last(12).0.starts_with("Добро пожаловать"));
    // Nobody can be their own referrer.
    let selfish = tg_user(14, "Гоша");
    h.say(&selfish, "/start ref_zzzzzzzz").await;
    assert_eq!(h.user(&selfish).await.referrer_id, None);
    // The referral screen shows the bot link with the code.
    h.press(&tg_user(11, "Анна"), "m:ref").await;
    let (text, _) = h.last(11);
    assert!(
        text.contains(&format!(
            "https://t.me/nyqorix_test_bot?start=ref_{}",
            referrer.ref_code
        )),
        "{text}"
    );
    assert!(text.contains("Приглашено: <b>1</b>"), "{text}");
}

#[tokio::test]
async fn menu_rendering_and_cabinet_links() {
    let h = H::with(
        TestApp::builder()
            .public_url("https://vpn.example.com")
            .build()
            .await,
    );
    let me = tg_user(21, "Иван");
    let u = h.start(&me).await;
    h.t.subscribe(u.id, "standard", 1).await;
    h.t.credit(u.id, Money::rubles(150)).await;
    h.say(&me, "/menu").await;
    let (text, buttons) = h.last(21);
    assert!(
        text.contains("Подписка: <b>Стандарт</b> · до 31.10.2026 (ещё 30 дн.)"),
        "{text}"
    );
    assert!(
        text.contains("Баланс: <b>150\u{a0}₽</b> · Устройства: 0 из 3"),
        "{text}"
    );
    assert_eq!(
        buttons,
        ["m:topup", "m:sub", "m:dev", "m:ref", "m:app", "m:help"]
    );
    // The cabinet button carries a one-time login link that works once.
    let urls = h.last_urls(21);
    assert_eq!(urls.len(), 1);
    let token = urls[0]
        .strip_prefix("https://vpn.example.com/auth/link?t=")
        .expect("login link");
    let who =
        h.t.portal()
            .consume_login_token(token, LoginPurpose::Lk)
            .await
            .unwrap();
    assert_eq!(who.id, u.id);
    assert!(h
        .t
        .portal()
        .consume_login_token(token, LoginPurpose::Lk)
        .await
        .is_err());
    // Navigation edits the same message.
    h.press(&me, "m:sub").await;
    let edit = h.tg().last_call("editMessageText").unwrap();
    assert_eq!(edit.params["message_id"], MENU);
    assert!(edit
        .text()
        .unwrap()
        .contains("Действует до <b>31.10.2026</b>"));
    // /cabinet and /start login give the same kind of link.
    h.say(&me, "/start login").await;
    let urls = h.last_urls(21);
    assert!(urls[0].starts_with("https://vpn.example.com/auth/link?t="));
    // /admin: only for administrators, with an admin login token; others
    // just get the menu (the command is not advertised).
    h.say(&me, "/admin").await;
    assert!(h.last(21).0.contains("🛡 <b>Nyqorix VPN</b>"));
    let owner = tg_user(OWNER_TG_ID, "Владелец");
    h.say(&owner, "/admin").await;
    let (text, _) = h.last(OWNER_TG_ID);
    assert!(text.contains("Админка"), "{text}");
    let urls = h.last_urls(OWNER_TG_ID);
    let t = urls[0]
        .strip_prefix("https://vpn.example.com/auth/link?t=")
        .expect("admin login link");
    // An admin token, not a cabinet one.
    assert!(h
        .t
        .portal()
        .consume_login_token(t, LoginPurpose::Lk)
        .await
        .is_err());
    assert!(h
        .t
        .portal()
        .consume_login_token(t, LoginPurpose::Admin)
        .await
        .is_ok());
}

#[tokio::test]
async fn no_cabinet_button_without_public_site() {
    let h = H::new().await;
    let me = tg_user(22, "Пётр");
    h.start(&me).await;
    assert!(h.last_urls(22).is_empty());
    h.say(&me, "/cabinet").await;
    assert!(h.last(22).0.contains("пока не подключён"));
    // /admin for the owner without a public site: the local link and the
    // SSH tunnel instruction.
    let owner = tg_user(OWNER_TG_ID, "Владелец");
    h.say(&owner, "/admin").await;
    let (text, _) = h.last(OWNER_TG_ID);
    assert!(text.contains("ssh -L 8090:127.0.0.1:8090"), "{text}");
    assert!(
        text.contains("http://127.0.0.1:8090/auth/link?t="),
        "{text}"
    );
    // Help, terms, paysupport.
    h.say(&me, "/help").await;
    assert!(h.last(22).0.contains("Поддержка: @Nyqorix_vpn"));
    h.say(&me, "/terms").await;
    assert!(h.last(22).0.contains("Условия использования"));
    h.say(&me, "/paysupport").await;
    assert!(h.last(22).0.contains("Вопросы по оплате"));
}

// ---- subscription -----------------------------------------------------------

#[tokio::test]
async fn trial_once() {
    let h = H::new().await;
    let me = tg_user(31, "Оля");
    let u = h.start(&me).await;
    h.press(&me, "m:sub").await;
    let (text, buttons) = h.last(31);
    assert!(text.contains("Сейчас подписки нет"), "{text}");
    assert_eq!(buttons[0], "trial");
    h.press(&me, "trial").await;
    let (text, buttons) = h.last(31);
    assert!(text.contains("Пробный период активирован"), "{text}");
    assert!(text.contains("до <b>04.10.2026</b>"), "{text}");
    assert_eq!(buttons, ["dv:add", "m:main"]);
    let o = h.t.portal().account_overview(u.id).await.unwrap();
    assert!(o.subscription.unwrap().is_trial);
    // Second time: refused with the reason.
    h.press(&me, "trial").await;
    assert!(h.last(31).0.contains("Пробный период уже использован"));
    // During the trial a higher plan is an upgrade: kind and price shown.
    h.press(&me, "sub:buy:premium").await;
    let (text, buttons) = h.last(31);
    assert!(text.contains("Повышение тарифа"), "{text}");
    assert!(text.contains("Стандарт → <b>Премиум</b>"), "{text}");
    assert!(text.contains("К оплате: <b>"), "{text}");
    assert!(buttons.contains(&"tp:5000".to_string()), "{buttons:?}");
}

#[tokio::test]
async fn buy_with_insufficient_funds_shows_top_up_path() {
    let h = H::new().await;
    let me = tg_user(41, "Дима");
    let u = h.start(&me).await;
    h.t.credit(u.id, Money::rubles(50)).await;
    h.press(&me, "sub:buy:standard").await;
    let (_, buttons) = h.last(41);
    assert_eq!(
        buttons,
        [
            "sub:q:standard:1",
            "sub:q:standard:3",
            "sub:q:standard:6",
            "sub:q:standard:12",
            "m:sub"
        ]
    );
    h.press(&me, "sub:q:standard:3").await;
    let (text, buttons) = h.last(41);
    assert!(text.contains("Новая подписка"), "{text}");
    assert!(text.contains("К оплате: <b>549\u{a0}₽</b>"), "{text}");
    assert!(text.contains("Не хватает <b>499\u{a0}₽</b>"), "{text}");
    assert_eq!(buttons, ["tp:49900", "m:topup", "sub:buy:standard"]);
    // A stale confirmation button: refused with the same top-up path.
    h.press(&me, "sub:ok:standard:3").await;
    let (text, buttons) = h.last(41);
    assert!(text.contains("Не хватает"), "{text}");
    assert_eq!(buttons[0], "tp:49900");
    assert!(h.t.portal().subscription(u.id).await.unwrap().is_none());
    // The top-up button leads to the payment methods for that amount.
    h.press(&me, "tp:49900").await;
    let (text, buttons) = h.last(41);
    assert!(text.contains("Пополнение на 499\u{a0}₽"), "{text}");
    assert_eq!(buttons, ["tp:49900:stars", "m:topup"]);
}

#[tokio::test]
async fn buy_renew_and_upgrade() {
    let h = H::new().await;
    let me = tg_user(42, "Женя");
    let u = h.start(&me).await;
    h.t.credit(u.id, Money::rubles(600)).await;
    h.press(&me, "sub:q:standard:3").await;
    let (text, buttons) = h.last(42);
    assert!(text.contains("Новая подписка"), "{text}");
    assert!(
        text.contains("Баланс: 600\u{a0}₽ → <b>51\u{a0}₽</b>"),
        "{text}"
    );
    assert_eq!(buttons, ["sub:ok:standard:3", "sub:buy:standard"]);
    h.press(&me, "sub:ok:standard:3").await;
    let (text, buttons) = h.last(42);
    assert!(text.contains("Подписка «Стандарт» оформлена"), "{text}");
    assert!(text.contains("Баланс: <b>51\u{a0}₽</b>"), "{text}");
    assert_eq!(buttons, ["dv:add", "m:main"]);
    let sub = h.t.portal().subscription(u.id).await.unwrap().unwrap();
    assert_eq!(sub.plan_id, "standard");
    // Renewal of the same plan: shown as such.
    h.t.credit(u.id, Money::rubles(148)).await;
    h.press(&me, "sub:q:standard:1").await;
    assert!(h.last(42).0.contains("Продление подписки"));
    // Upgrade for the remaining 90 days: (299 − 199) · 90/30 = 300 ₽.
    h.press(&me, "sub:upq:premium").await;
    let (text, buttons) = h.last(42);
    assert!(text.contains("Повышение тарифа"), "{text}");
    assert!(text.contains("К оплате: <b>300\u{a0}₽</b>"), "{text}");
    assert!(text.contains("Не хватает <b>101\u{a0}₽</b>"), "{text}");
    assert_eq!(buttons, ["tp:10100", "m:topup", "m:sub"]);
    h.t.credit(u.id, Money::rubles(101)).await;
    h.press(&me, "sub:upq:premium").await;
    let (text, buttons) = h.last(42);
    assert!(
        text.contains("Баланс: 300\u{a0}₽ → <b>0\u{a0}₽</b>"),
        "{text}"
    );
    assert_eq!(buttons, ["sub:up:premium", "m:sub"]);
    h.press(&me, "sub:up:premium").await;
    let (text, _) = h.last(42);
    assert!(text.contains("Тариф повышен до «Премиум»"), "{text}");
    let sub = h.t.portal().subscription(u.id).await.unwrap().unwrap();
    assert_eq!(sub.plan_id, "premium");
    // A lower plan while active is refused with the reason.
    h.press(&me, "sub:buy:standard").await;
    assert!(h.last(42).0.contains("более дешёвый тариф"));
    // Auto-renewal toggle.
    h.press(&me, "sub:auto:1").await;
    let (text, buttons) = h.last(42);
    assert!(text.contains("Автопродление включено"), "{text}");
    assert!(buttons.contains(&"sub:auto:0".to_string()));
    assert!(
        h.t.portal()
            .subscription(u.id)
            .await
            .unwrap()
            .unwrap()
            .auto_renew
    );
}

#[tokio::test]
async fn purchase_after_expiry_promises_quick_resume() {
    let h = H::new().await;
    let me = tg_user(43, "Лена");
    let u = h.start(&me).await;
    h.t.subscribe(u.id, "standard", 1).await;
    h.t.portal()
        .add_device(u.id, "", Platform::Nyqorix)
        .await
        .unwrap();
    h.t.advance(31 * 86_400);
    h.t.tick().await;
    h.t.credit(u.id, Money::rubles(199)).await;
    h.press(&me, "sub:ok:standard:1").await;
    let (text, _) = h.last(43);
    assert!(text.contains("в течение нескольких секунд"), "{text}");
}

// ---- top-up -----------------------------------------------------------------

#[tokio::test]
async fn custom_amount_via_text() {
    let h = H::new().await;
    let me = tg_user(51, "Кира");
    h.start(&me).await;
    h.press(&me, "m:topup").await;
    let (_, buttons) = h.last(51);
    assert_eq!(
        buttons,
        [
            "tp:10000",
            "tp:30000",
            "tp:50000",
            "tp:100000",
            "tp:custom",
            "m:main"
        ]
    );
    h.press(&me, "tp:custom").await;
    assert!(h.last(51).0.contains("Введите сумму"));
    h.say(&me, "много").await;
    assert!(h.last(51).0.contains("Не понял сумму"));
    h.say(&me, "10").await;
    assert!(h.last(51).0.contains("от 50\u{a0}₽"));
    h.say(&me, "750,50").await;
    let (text, buttons) = h.last(51);
    assert!(text.contains("Пополнение на 750,50\u{a0}₽"), "{text}");
    assert_eq!(buttons, ["tp:75050:stars", "m:topup"]);
    // The question is answered: the next text is just a message again.
    h.say(&me, "750").await;
    assert!(h.last(51).0.contains("🛡 <b>Nyqorix VPN</b>"));
}

#[tokio::test]
async fn stars_top_up_via_polling_credits_once() {
    let h = H::new().await;
    let me = tg_user(61, "Слава");
    let (stop_tx, stop_rx) = shutdown();
    let runner = tokio::spawn(run(h.t.app.clone(), stop_rx));
    let tg = h.tg();
    tg.push_text(&me, "/start");
    assert!(!tg.wait_for_calls("sendMessage", 1, WAIT).await.is_empty());
    assert_eq!(tg.call_count("setMyCommands"), 1);
    assert_eq!(tg.call_count("deleteWebhook"), 1);
    tg.push_callback(&me, "tp:30000:stars", MENU);
    let inv = tg.wait_for_calls("sendInvoice", 1, WAIT).await;
    let p = &inv[0].params;
    assert_eq!(p["chat_id"], 61);
    assert_eq!(p["title"], "Пополнение баланса");
    assert_eq!(p["description"], "Nyqorix VPN: +300\u{a0}₽ на баланс");
    assert_eq!(p["currency"], "XTR");
    assert_eq!(p["provider_token"], "");
    assert_eq!(
        p["prices"],
        json!([{ "label": "Пополнение", "amount": 200 }])
    );
    let payment_id = p["payload"].as_str().unwrap().to_string();
    let payment = h.t.portal().payment(&payment_id).await.unwrap();
    assert_eq!(payment.status, PaymentStatus::Pending);
    assert_eq!(payment.provider, Provider::Stars);
    // The menu tells where the invoice is.
    let edits = tg.wait_for_calls("editMessageText", 1, WAIT).await;
    assert!(edits
        .last()
        .unwrap()
        .text()
        .unwrap()
        .contains("Счёт на 300"));

    // Telegram: pre_checkout_query → ok → successful_payment.
    let sim = tg.pay_last_invoice(&me).unwrap();
    let ans = tg.wait_for_calls("answerPreCheckoutQuery", 1, WAIT).await;
    assert_eq!(
        ans[0].params["pre_checkout_query_id"],
        sim.query_id.as_str()
    );
    assert_eq!(ans[0].params["ok"], true);
    // The notification from the outbox arrives (the sender is woken).
    let mut credited = false;
    for _ in 0..100 {
        if h.tg()
            .sent_texts(61)
            .iter()
            .any(|t| t.contains("Баланс пополнен на 300\u{a0}₽"))
        {
            credited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(credited, "payment notification sent");
    let u = h.t.portal().user_by_tg(61).await.unwrap();
    assert_eq!(u.balance, Money::rubles(300));

    // The same successful_payment delivered again: no second credit.
    let again = tg.push_successful_payment(&me, &payment_id, "XTR", 200, &sim.charge_id);
    for _ in 0..200 {
        if h.bot.saved_offset().await.unwrap_or(0) > again {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        h.bot.saved_offset().await.unwrap() > again,
        "offset persisted"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let u = h.t.portal().user_by_tg(61).await.unwrap();
    assert_eq!(u.balance, Money::rubles(300));
    let topups =
        h.t.portal()
            .ledger(u.id, 50)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == LedgerKind::Topup)
            .count();
    assert_eq!(topups, 1);
    let notices = h
        .tg()
        .sent_texts(61)
        .iter()
        .filter(|t| t.contains("Баланс пополнен"))
        .count();
    assert_eq!(notices, 1);
    assert_eq!(
        h.t.portal().payment(&payment_id).await.unwrap().status,
        PaymentStatus::Paid
    );

    stop_tx.send(true).unwrap();
    tokio::time::timeout(WAIT, runner)
        .await
        .expect("the bot stops on shutdown")
        .unwrap();
}

#[tokio::test]
async fn pre_checkout_refusals() {
    let h = H::new().await;
    let me = tg_user(62, "Рома");
    let u = h.start(&me).await;
    let p =
        h.t.portal()
            .create_topup(u.id, Money::rubles(300), Provider::Stars)
            .await
            .unwrap();
    // Wrong amount.
    h.feed(pre_checkout_update(&me, "pcq-1", &p.id, "XTR", 199))
        .await;
    let a = h.tg().last_call("answerPreCheckoutQuery").unwrap().params;
    assert_eq!(a["ok"], false);
    assert!(a["error_message"]
        .as_str()
        .unwrap()
        .contains("не совпадает"));
    // Another user's invoice.
    h.start(&tg_user(63, "Чужой")).await;
    h.feed(pre_checkout_update(
        &tg_user(63, "Чужой"),
        "pcq-2",
        &p.id,
        "XTR",
        200,
    ))
    .await;
    let a = h.tg().last_call("answerPreCheckoutQuery").unwrap().params;
    assert_eq!(a["ok"], false);
    // A successful_payment that does not match is not credited, and the
    // user is told what to do.
    h.feed(successful_payment_update(&me, 99, &p.id, "XTR", 1, "ch-1"))
        .await;
    assert_eq!(h.user(&me).await.balance, Money::ZERO);
    assert!(h
        .last(62)
        .0
        .contains("зачислить его автоматически не удалось"));
}

// ---- devices ----------------------------------------------------------------

#[tokio::test]
async fn add_device_sends_profile_and_schedules_deletion() {
    let h = H::new().await;
    let me = tg_user(71, "Миша");
    let u = h.start(&me).await;
    h.t.subscribe(u.id, "standard", 1).await;
    h.press(&me, "m:dev").await;
    let (text, buttons) = h.last(71);
    assert!(text.contains("Устройств пока нет"), "{text}");
    assert_eq!(buttons, ["dv:add", "m:main"]);
    h.press(&me, "dv:add").await;
    assert_eq!(h.last(71).1, ["dv:add:nyqorix", "dv:add:wg", "m:dev"]);
    h.tg().clear_calls();
    h.press(&me, "dv:add:nyqorix").await;

    let devs = h.t.portal().list_devices(u.id).await.unwrap();
    assert_eq!(devs.len(), 1);
    let dev = &devs[0];
    assert_eq!(dev.name, "Устройство 1");
    let cp = h.t.fake().device(&dev.id).unwrap();
    assert_eq!(cp.owner.as_deref(), Some("tg:71"));
    // The menu says what happened.
    let edit = h.tg().last_call("editMessageText").unwrap();
    assert!(edit
        .text()
        .unwrap()
        .contains("Устройство «Устройство 1» добавлено"));
    // QR (PNG), profile file and the link.
    let photo = h.tg().last_call("sendPhoto").unwrap();
    assert_eq!(photo.files[0].content_type, "image/png");
    assert!(photo.files[0].data.starts_with(b"\x89PNG"));
    assert_eq!(photo.params["protect_content"], "true");
    let doc = h.tg().last_call("sendDocument").unwrap();
    assert_eq!(doc.files[0].filename, "nyqorix-Устройство 1.nyqorix");
    let profile = Profile::parse_any(std::str::from_utf8(&doc.files[0].data).unwrap()).unwrap();
    assert_eq!(profile.device_id, dev.id);
    let link_msg = h.tg().last_call("sendMessage").unwrap();
    assert!(link_msg.text().unwrap().contains("<code>nyqorix://import/"));
    // All three are scheduled for deletion after 15 minutes.
    let now = h.t.now();
    assert!(h
        .t
        .portal()
        .due_deletes(now + 899, 100)
        .await
        .unwrap()
        .is_empty());
    let due = h.t.portal().due_deletes(now + 900, 100).await.unwrap();
    assert_eq!(due.len(), 3);
    assert!(due.iter().all(|(chat, _)| *chat == 71));
    // The deleter removes them when the time comes.
    assert_eq!(h.bot.delete_due_once(100).await.unwrap(), 0);
    h.t.advance(900);
    assert_eq!(h.bot.delete_due_once(100).await.unwrap(), 3);
    let deleted: Vec<i64> = h
        .tg()
        .calls_of("deleteMessage")
        .iter()
        .map(|c| c.params["message_id"].as_i64().unwrap())
        .collect();
    let mut want: Vec<i64> = due.iter().map(|(_, m)| *m).collect();
    want.sort();
    let mut got = deleted.clone();
    got.sort();
    assert_eq!(got, want);
    assert!(h
        .t
        .portal()
        .due_deletes(now + 10_000, 100)
        .await
        .unwrap()
        .is_empty());

    // WireGuard: QR of the wg-quick text and a .conf file.
    h.tg().clear_calls();
    h.press(&me, "dv:add:wg").await;
    let doc = h.tg().last_call("sendDocument").unwrap();
    assert!(doc.files[0].filename.ends_with(".conf"));
    assert!(doc.files[0].filename.len() <= 15 + 5);
    let conf = String::from_utf8(doc.files[0].data.clone()).unwrap();
    assert!(conf.contains("[Interface]") && conf.contains("[Peer]"));
    assert_eq!(h.tg().call_count("sendPhoto"), 1);
    assert_eq!(h.tg().call_count("sendMessage"), 0, "no link for WireGuard");
}

#[tokio::test]
async fn device_limit_and_no_subscription_messages() {
    let h = H::new().await;
    let me = tg_user(72, "Нина");
    let u = h.start(&me).await;
    // Without a subscription.
    h.press(&me, "dv:add").await;
    let (text, buttons) = h.last(72);
    assert!(text.contains("Нет активной подписки"), "{text}");
    assert_eq!(buttons[0], "m:sub");
    h.t.subscribe(u.id, "standard", 1).await;
    for _ in 0..3 {
        h.t.portal()
            .add_device(u.id, "", Platform::Wireguard)
            .await
            .unwrap();
    }
    h.press(&me, "dv:add").await;
    let (text, buttons) = h.last(72);
    assert!(
        text.contains("Достигнут лимит устройств по тарифу (3)"),
        "{text}"
    );
    assert_eq!(buttons, ["m:sub", "m:dev"]);
    // An old platform button hits the same limit in the domain.
    h.press(&me, "dv:add:nyqorix").await;
    assert!(h.last(72).0.contains("Достигнут лимит устройств"));
    assert_eq!(h.t.portal().list_devices(u.id).await.unwrap().len(), 3);
    h.press(&me, "m:dev").await;
    assert!(h.last(72).0.contains("Устройства</b> — 3 из 3"));
}

#[tokio::test]
async fn reissue_and_delete_need_confirmation() {
    let h = H::new().await;
    let me = tg_user(73, "Олег");
    let u = h.start(&me).await;
    h.t.subscribe(u.id, "standard", 1).await;
    let d =
        h.t.portal()
            .add_device(u.id, "Ноутбук", Platform::Wireguard)
            .await
            .unwrap()
            .device;
    h.press(&me, &format!("dv:{}", d.id)).await;
    let (text, buttons) = h.last(73);
    assert!(text.contains("<b>Ноутбук</b>") && text.contains("✅ работает"));
    assert_eq!(
        buttons,
        [
            format!("dv:re:{}", d.id),
            format!("dv:rn:{}", d.id),
            format!("dv:del:{}", d.id),
            "m:dev".into()
        ]
    );
    // Reissue: a question first, nothing changes yet.
    let issued_before = h.t.fake().issued();
    h.press(&me, &format!("dv:re:{}", d.id)).await;
    let (text, buttons) = h.last(73);
    assert!(text.contains("Перевыпустить профиль «Ноутбук»?"), "{text}");
    assert_eq!(
        buttons,
        [format!("dv:re!:{}", d.id), format!("dv:{}", d.id)]
    );
    assert_eq!(h.t.fake().issued(), issued_before);
    h.tg().clear_calls();
    h.press(&me, &format!("dv:re!:{}", d.id)).await;
    assert_eq!(h.t.fake().issued(), issued_before + 1);
    assert!(h
        .tg()
        .last_call("editMessageText")
        .unwrap()
        .text()
        .unwrap()
        .contains("Новый профиль для «Ноутбук» готов"));
    assert_eq!(h.tg().call_count("sendPhoto"), 1);
    assert_eq!(h.tg().call_count("sendDocument"), 1);
    // Delete: a question first.
    h.press(&me, &format!("dv:del:{}", d.id)).await;
    let (text, buttons) = h.last(73);
    assert!(text.contains("Удалить устройство «Ноутбук»?"), "{text}");
    assert_eq!(
        buttons,
        [format!("dv:del!:{}", d.id), format!("dv:{}", d.id)]
    );
    assert_eq!(h.t.portal().list_devices(u.id).await.unwrap().len(), 1);
    h.press(&me, &format!("dv:del!:{}", d.id)).await;
    let (text, _) = h.last(73);
    assert!(text.contains("Устройство «Ноутбук» удалено"), "{text}");
    assert!(h.t.portal().list_devices(u.id).await.unwrap().is_empty());
    assert!(h.t.fake().device(&d.id).unwrap().revoked_at.is_some());
    // The old buttons now say the device is gone.
    h.press(&me, &format!("dv:{}", d.id)).await;
    assert!(h.last(73).0.contains("Этого устройства уже нет"));
}

#[tokio::test]
async fn rename_via_text_input() {
    let h = H::new().await;
    let me = tg_user(74, "Паша");
    let u = h.start(&me).await;
    h.t.subscribe(u.id, "standard", 1).await;
    let d =
        h.t.portal()
            .add_device(u.id, "", Platform::Nyqorix)
            .await
            .unwrap()
            .device;
    h.press(&me, &format!("dv:rn:{}", d.id)).await;
    let (text, buttons) = h.last(74);
    assert!(
        text.contains("Введите новое имя для «Устройство 1»"),
        "{text}"
    );
    assert_eq!(buttons, [format!("dv:{}", d.id)]);
    // Too long: explained, still waiting.
    h.say(&me, &"x".repeat(40)).await;
    assert!(h.last(74).0.contains("от 1 до 32 символов"));
    h.say(&me, "Мой <телефон>").await;
    let (text, _) = h.last(74);
    assert!(text.starts_with("✅ Имя изменено."), "{text}");
    assert!(text.contains("<b>Мой &lt;телефон&gt;</b>"), "{text}");
    let devs = h.t.portal().list_devices(u.id).await.unwrap();
    assert_eq!(devs[0].name, "Мой <телефон>");
    // Pressing another button cancels a pending question.
    h.press(&me, &format!("dv:rn:{}", d.id)).await;
    h.press(&me, "m:main").await;
    h.say(&me, "Другое имя").await;
    assert_eq!(
        h.t.portal().list_devices(u.id).await.unwrap()[0].name,
        "Мой <телефон>"
    );
}

// ---- notifications, broadcasts ------------------------------------------------

#[tokio::test]
async fn expiry_notifications_from_outbox() {
    let h = H::new().await;
    let me = tg_user(81, "Таня");
    let u = h.start(&me).await;
    h.t.subscribe(u.id, "standard", 1).await;
    h.t.portal()
        .add_device(u.id, "", Platform::Nyqorix)
        .await
        .unwrap();
    // Three days before: a reminder.
    h.t.advance(27 * 86_400);
    h.t.tick().await;
    let pass = h.bot.send_outbox_once(50).await.unwrap();
    assert_eq!(pass.sent, 1);
    let (text, buttons) = h.last(81);
    assert!(
        text.contains("Подписка заканчивается через 3 дня"),
        "{text}"
    );
    assert!(text.contains("31.10.2026"), "{text}");
    assert_eq!(buttons, ["m:sub"]);
    // Expired: devices suspended, the user is told.
    h.t.advance(3 * 86_400 + 1);
    h.t.tick().await;
    h.bot.send_outbox_once(50).await.unwrap();
    let texts = h.tg().sent_texts(81);
    assert!(texts.iter().any(|t| t.contains("Подписка закончилась")));
    assert!(h
        .t
        .fake()
        .active_devices_of("tg:81")
        .iter()
        .all(|d| d.suspended));
    // Nothing is sent twice.
    assert_eq!(h.bot.send_outbox_once(50).await.unwrap().sent, 0);
}

#[tokio::test]
async fn outbox_marks_bot_blocked_on_403() {
    let h = H::new().await;
    let me = tg_user(82, "Юра");
    let u = h.start(&me).await;
    h.t.portal()
        .enqueue(
            u.id,
            &nyqorix_portal_core::domain::Notification::DevicesResumed {},
        )
        .await
        .unwrap();
    h.tg().block_chat(82);
    let pass = h.bot.send_outbox_once(50).await.unwrap();
    assert_eq!((pass.sent, pass.failed), (0, 1));
    assert!(h.user(&me).await.bot_blocked);
}

#[tokio::test]
async fn broadcast_handles_429_and_403_and_resumes() {
    let h = H::new().await;
    let owner = h.t.owner().await;
    let a = h.start(&tg_user(91, "А")).await;
    let b = h.start(&tg_user(92, "Б")).await;
    let _c = h.start(&tg_user(93, "В")).await;
    let bc =
        h.t.portal()
            .create_broadcast(&owner, "Новости <важно> & срочно")
            .await
            .unwrap();
    assert_eq!(bc.total, 4);
    h.tg().clear_calls();
    h.tg().block_chat(92);
    h.tg().fail_next(
        "sendMessage",
        429,
        "Too Many Requests: retry after 1",
        Some(1),
    );
    let (_tx, mut rx) = shutdown();
    let started = std::time::Instant::now();
    let r = h.bot.run_active_broadcast(&mut rx).await.unwrap().unwrap();
    assert_eq!((r.sent, r.failed), (3, 1));
    assert!(!r.interrupted);
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "waited for retry_after"
    );
    let done = h.t.portal().broadcast(bc.id).await.unwrap();
    assert_eq!(
        done.status,
        nyqorix_portal_core::domain::BroadcastStatus::Done
    );
    assert_eq!((done.sent, done.failed), (3, 1));
    // 403 → the user is marked.
    assert!(h.t.portal().user_by_id(b.id).await.unwrap().bot_blocked);
    // Escaped text to everyone else.
    for chat in [OWNER_TG_ID, 91, 93] {
        let texts = h.tg().sent_texts(chat);
        assert_eq!(texts, ["Новости &lt;важно&gt; &amp; срочно"], "chat {chat}");
    }
    // Pace: no faster than 25 messages per second.
    assert!(h.bot.run_active_broadcast(&mut rx).await.unwrap().is_none());

    // Resume after a restart: the cursor says who already got it.
    let bc2 =
        h.t.portal()
            .create_broadcast(&owner, "Второе сообщение")
            .await
            .unwrap();
    h.t.portal()
        .broadcast_progress(bc2.id, a.id, 2, 0)
        .await
        .unwrap();
    h.tg().clear_calls();
    let r = h.bot.run_active_broadcast(&mut rx).await.unwrap().unwrap();
    assert_eq!((r.sent, r.failed), (1, 0), "only users after the cursor");
    assert_eq!(h.tg().sent_texts(93), ["Второе сообщение"]);
    assert!(h.tg().sent_texts(91).is_empty());
    let done = h.t.portal().broadcast(bc2.id).await.unwrap();
    assert_eq!(done.sent, 3);

    // A cancelled broadcast is not sent.
    let bc3 =
        h.t.portal()
            .create_broadcast(&owner, "Отменено")
            .await
            .unwrap();
    h.t.portal().cancel_broadcast(&owner, bc3.id).await.unwrap();
    assert!(h.bot.run_active_broadcast(&mut rx).await.unwrap().is_none());
}

#[tokio::test]
async fn broadcast_pace_is_at_most_25_per_second() {
    let h = H::new().await;
    let owner = h.t.owner().await;
    for i in 0..30 {
        h.t.user(1000 + i, "Подписчик").await;
    }
    h.t.portal()
        .create_broadcast(&owner, "Привет")
        .await
        .unwrap();
    let (_tx, mut rx) = shutdown();
    let started = std::time::Instant::now();
    let r = h.bot.run_active_broadcast(&mut rx).await.unwrap().unwrap();
    assert_eq!(r.sent, 31);
    // 31 messages at 40 ms intervals: at least 1.2 s.
    assert!(
        started.elapsed() >= Duration::from_millis(1200),
        "{:?}",
        started.elapsed()
    );
}

// ---- webhook ------------------------------------------------------------------

#[tokio::test]
async fn webhook_checks_the_secret() {
    let t = TestApp::builder().webhook(true).build().await;
    let router = webhook_router(t.app.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let url = format!("http://{addr}/tg/webhook");
    let me = tg_user(101, "Веб");
    let mut upd = text_update(&me, 1, "/start");
    upd["update_id"] = json!(1);
    let (status, _) = post_update(&url, Some("wrong-secret"), &upd).await.unwrap();
    assert_eq!(status, 403);
    let (status, _) = post_update(&url, None, &upd).await.unwrap();
    assert_eq!(status, 401);
    assert!(t.portal().user_by_tg(101).await.is_err(), "nothing handled");
    let (status, _) = post_update(&url, Some(WEBHOOK_SECRET), &upd).await.unwrap();
    assert_eq!(status, 200);
    assert!(t.portal().user_by_tg(101).await.is_ok());
    assert!(!t.telegram.sent_texts(101).is_empty());
    // Garbage with the right secret is acknowledged (no redelivery loop).
    let (status, _) = post_update(&url, Some(WEBHOOK_SECRET), &json!({"nope": 1}))
        .await
        .unwrap();
    assert_eq!(status, 200);

    // run() in webhook mode registers the webhook instead of polling.
    let (tx, rx) = shutdown();
    let runner = tokio::spawn(run(t.app.clone(), rx));
    assert!(!t
        .telegram
        .wait_for_calls("setWebhook", 1, WAIT)
        .await
        .is_empty());
    let (hook_url, secret) = t.telegram.webhook().unwrap();
    assert_eq!(hook_url, "https://vpn.example.com/tg/webhook");
    assert_eq!(secret.as_deref(), Some(WEBHOOK_SECRET));
    assert_eq!(t.telegram.call_count("getUpdates"), 0);
    tx.send(true).unwrap();
    tokio::time::timeout(WAIT, runner).await.unwrap().unwrap();
}

#[tokio::test]
async fn webhook_refuses_everything_in_polling_mode() {
    let t = TestApp::start().await;
    let router = webhook_router(t.app.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let url = format!("http://{addr}/tg/webhook");
    let mut upd = text_update(&tg_user(102, "X"), 1, "/start");
    upd["update_id"] = json!(1);
    let (status, _) = post_update(&url, Some(WEBHOOK_SECRET), &upd).await.unwrap();
    assert_eq!(status, 403);
}

// ---- maintenance, blocking, limits ------------------------------------------

#[tokio::test]
async fn maintenance_mode() {
    let h = H::new().await;
    let me = tg_user(111, "Гость");
    let u = h.start(&me).await;
    let p =
        h.t.portal()
            .create_topup(u.id, Money::rubles(100), Provider::Stars)
            .await
            .unwrap();
    h.settings(json!({"maintenance": true, "maintenance_text": "Работы до 18:00 <МСК>"}))
        .await;
    h.say(&me, "/menu").await;
    let (text, buttons) = h.last(111);
    assert_eq!(text, "🛠 Работы до 18:00 &lt;МСК&gt;");
    assert!(buttons.is_empty());
    let q = h.press(&me, "m:sub").await;
    let a = h.answer_of(&q);
    assert_eq!(a["show_alert"], true);
    assert_eq!(a["text"], "🛠 Работы до 18:00 <МСК>");
    // Administrators keep working.
    let owner = tg_user(OWNER_TG_ID, "Владелец");
    h.say(&owner, "/menu").await;
    assert!(h.last(OWNER_TG_ID).0.contains("🛡 <b>Nyqorix VPN</b>"));
    // Payments are still accepted.
    h.feed(pre_checkout_update(
        &me,
        "pcq-m",
        &p.id,
        "XTR",
        p.stars.unwrap(),
    ))
    .await;
    assert_eq!(
        h.tg().last_call("answerPreCheckoutQuery").unwrap().params["ok"],
        true
    );
    h.settings(json!({"maintenance": false})).await;
    h.say(&me, "/menu").await;
    assert!(h.last(111).0.contains("🛡 <b>Nyqorix VPN</b>"));
}

#[tokio::test]
async fn blocked_user_is_told_and_cannot_pay() {
    let h = H::new().await;
    let me = tg_user(121, "Нарушитель");
    let u = h.start(&me).await;
    let p =
        h.t.portal()
            .create_topup(u.id, Money::rubles(100), Provider::Stars)
            .await
            .unwrap();
    let owner = h.t.owner().await;
    h.t.portal()
        .set_blocked(&owner, u.id, true, Some("спам <рассылки>"))
        .await
        .unwrap();
    h.say(&me, "/start").await;
    let (text, buttons) = h.last(121);
    assert!(text.contains("Ваш аккаунт заблокирован"), "{text}");
    assert!(text.contains("Причина: спам &lt;рассылки&gt;"), "{text}");
    assert!(buttons.is_empty());
    let q = h.press(&me, "m:dev").await;
    let a = h.answer_of(&q);
    assert_eq!(a["show_alert"], true);
    assert!(a["text"].as_str().unwrap().contains("заблокирован"));
    h.feed(pre_checkout_update(
        &me,
        "pcq-b",
        &p.id,
        "XTR",
        p.stars.unwrap(),
    ))
    .await;
    let a = h.tg().last_call("answerPreCheckoutQuery").unwrap().params;
    assert_eq!(a["ok"], false);
    assert!(a["error_message"]
        .as_str()
        .unwrap()
        .contains("заблокирован"));
}

#[tokio::test]
async fn rate_limit_30_per_minute() {
    let h = H::new().await;
    let me = tg_user(131, "Торопыга");
    for _ in 0..33 {
        h.say(&me, "/menu").await;
    }
    let texts = h.tg().sent_texts(131);
    assert_eq!(texts.len(), 31, "30 menus and one warning");
    assert!(texts[30].contains("Слишком много действий"));
    // Buttons are answered with the same text.
    let q = h.press(&me, "m:sub").await;
    assert!(h.answer_of(&q)["text"]
        .as_str()
        .unwrap()
        .contains("Слишком много"));
    // Others are not affected.
    h.say(&tg_user(132, "Спокойный"), "/menu").await;
    assert_eq!(h.tg().sent_texts(132).len(), 1);
}

#[tokio::test]
async fn chat_member_updates_track_bot_blocking() {
    let h = H::new().await;
    let me = tg_user(141, "Уходящий");
    h.start(&me).await;
    h.feed(chat_member_update(&me, "kicked")).await;
    assert!(h.user(&me).await.bot_blocked);
    h.feed(chat_member_update(&me, "member")).await;
    assert!(!h.user(&me).await.bot_blocked);
    // Unknown users are ignored.
    h.feed(chat_member_update(&tg_user(142, "Незнакомец"), "kicked"))
        .await;
    assert!(h.t.portal().user_by_tg(142).await.is_err());
}

#[tokio::test]
async fn stale_buttons_reopen_the_menu() {
    let h = H::new().await;
    let me = tg_user(151, "Старожил");
    h.start(&me).await;
    let q = h.press(&me, "legacy:button").await;
    assert!(h.answer_of(&q)["text"]
        .as_str()
        .unwrap()
        .contains("устарела"));
    assert!(h.last(151).0.contains("🛡 <b>Nyqorix VPN</b>"));
}

// ---- app download -------------------------------------------------------------

#[tokio::test]
async fn apk_is_uploaded_once_then_sent_by_file_id() {
    let h = H::new().await;
    let me = tg_user(161, "Андроид");
    h.start(&me).await;
    let downloads = h.t.app.config.downloads_dir();
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("nyqorix-1.4.0.apk"), b"PK\x03\x04fake apk").unwrap();
    h.settings(json!({"app_file": "nyqorix-1.4.0.apk", "app_version": "1.4.0", "app_size": 12}))
        .await;
    h.press(&me, "m:app").await;
    let (text, buttons) = h.last(161);
    assert!(text.contains("версия 1.4.0"), "{text}");
    assert_eq!(buttons, ["app:apk", "m:main"]);
    h.press(&me, "app:apk").await;
    let first = h.tg().wait_for_calls("sendDocument", 1, WAIT).await;
    assert_eq!(first[0].files[0].filename, "Nyqorix-VPN-1.4.0.apk");
    assert_eq!(
        first[0].files[0].content_type,
        "application/vnd.android.package-archive"
    );
    // The file_id is cached once the upload returns.
    for _ in 0..100 {
        if h.t
            .portal()
            .kv_get(nyqorix_portal_bot::delivery::KV_APK_FILE_ID)
            .await
            .unwrap()
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    h.press(&me, "app:apk").await;
    let second = h.tg().wait_for_calls("sendDocument", 2, WAIT).await;
    assert!(second[1].files.is_empty(), "sent by file_id");
    assert!(second[1].params["document"]
        .as_str()
        .unwrap()
        .starts_with("DocFileId"));
}

#[tokio::test]
async fn apk_falls_back_to_external_link() {
    let h = H::new().await;
    let me = tg_user(162, "Ссылка");
    h.start(&me).await;
    h.press(&me, "m:app").await;
    assert!(h.last(162).0.contains("скоро появится"));
    h.settings(json!({"app_external_url": "https://github.com/x/releases/app.apk"}))
        .await;
    h.press(&me, "m:app").await;
    let urls = h.last_urls(162);
    assert_eq!(urls[0], "https://github.com/x/releases/app.apk");
}

#[tokio::test]
async fn cryptobot_top_up() {
    let h = H::with(TestApp::builder().cryptobot(true).build().await);
    let me = tg_user(171, "Крипто");
    let u = h.start(&me).await;
    h.press(&me, "tp:30000").await;
    let (text, buttons) = h.last(171);
    assert!(text.contains("CryptoBot"), "{text}");
    assert_eq!(buttons, ["tp:30000:stars", "tp:30000:cb", "m:topup"]);
    h.press(&me, "tp:30000:cb").await;
    let (text, _) = h.last(171);
    assert!(text.contains("Счёт CryptoBot на 300\u{a0}₽"), "{text}");
    let urls = h.last_urls(171);
    assert!(
        urls[0].starts_with("https://t.me/CryptoTestnetBot?start="),
        "{urls:?}"
    );
    let cb = h.t.cryptobot.as_ref().unwrap();
    let create = cb.last_create().unwrap();
    assert_eq!(create["amount"], "300.00");
    // Paid in CryptoBot; the scheduler polls it; the bot notifies.
    let payments =
        h.t.portal()
            .list_payments(&nyqorix_portal_core::domain::PaymentFilter {
                user_id: Some(u.id),
                page: 1,
                per_page: 10,
                ..Default::default()
            })
            .await
            .unwrap();
    let invoice_id: i64 = payments.items[0]
        .provider_ref
        .as_deref()
        .unwrap()
        .parse()
        .unwrap();
    cb.mark_paid(invoice_id, "USDT", "3.21");
    h.t.tick().await;
    assert_eq!(h.user(&me).await.balance, Money::rubles(300));
    assert_eq!(h.bot.send_outbox_once(50).await.unwrap().sent, 1);
    assert!(h.last(171).0.contains("Баланс пополнен на 300\u{a0}₽"));
}

//! Devices, payments (Stars, CryptoBot, refunds), referrals, login tokens,
//! sessions, blocking, outbox, settings, metrics and servers through the
//! [`Portal`] facade (design §6–§7, §10, §12).

use std::sync::Arc;

use serde_json::json;

use super::billing::SUSPEND_REASON_BLOCKED;
use super::tests_billing::{assert_ledger_ok, notifications, patch};
use super::*;
use crate::money::Money;
use crate::testing::{TestApp, FAKE_SERVER_ID};
use crate::util::DAY;

fn stars_check(stars: i64) -> AmountCheck {
    AmountCheck::Stars {
        currency: "XTR".into(),
        total_amount: stars,
    }
}

#[tokio::test]
async fn devices_limits_names_owner_and_one_time_profiles() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1001, "Иван").await;
    assert_eq!(
        p.add_device(u.id, "", Platform::Nyqorix).await.unwrap_err(),
        PortalError::NoActiveSubscription
    );
    p.start_trial(u.id).await.unwrap();

    let a = p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();
    assert_eq!(a.device.name, "Устройство 1");
    assert!(a.wireguard_conf.is_none());
    assert!(a.link.starts_with("nyqorix://import/"));
    let prof = nyqorix_common::Profile::parse_any(&a.link).unwrap();
    assert_eq!(prof.device_id, a.device.id);
    assert_eq!(
        nyqorix_common::Profile::parse_any(&a.profile_json).unwrap(),
        prof
    );
    assert_eq!(a.profile_filename(), "nyqorix-Устройство 1.nyqorix");
    // Secrets never reach Debug output.
    let dbg = format!("{a:?}");
    assert!(!dbg.contains(&a.link) && !dbg.contains("PrivateKey"));

    let b = p
        .add_device(u.id, "  Ноутбук  ", Platform::Wireguard)
        .await
        .unwrap();
    assert_eq!(b.device.name, "Ноутбук");
    let conf = b.wireguard_conf.clone().unwrap();
    assert!(conf.contains("[Interface]\nPrivateKey = "));
    assert!(conf.contains("Endpoint = 203.0.113.10:51820"));
    assert_eq!(b.wireguard_filename(), "nyqorix-Noutbuk.conf");
    let c = p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();
    assert_eq!(c.device.name, "Устройство 3");
    // Limit of the plan (standard: 3).
    assert_eq!(
        p.add_device(u.id, "", Platform::Nyqorix).await.unwrap_err(),
        PortalError::DeviceLimit { limit: 3 }
    );

    // In the control plane: owner tg:<id>, name "<tg_id>:<name>".
    let cp = t.fake().active_devices_of("tg:1001");
    assert_eq!(cp.len(), 3);
    assert_eq!(cp[1].name, "1001:Ноутбук");
    assert!(t
        .fake()
        .devices()
        .iter()
        .all(|d| d.owner.as_deref() == Some("tg:1001")));

    // Names: 1–32 characters, one line.
    for bad in ["a\nb", &"я".repeat(33)] {
        assert!(matches!(
            p.rename_device(u.id, &a.device.id, bad).await,
            Err(PortalError::InvalidInput(_))
        ));
    }
    p.rename_device(u.id, &a.device.id, "Телефон мамы")
        .await
        .unwrap();
    assert_eq!(
        p.device(u.id, &a.device.id).await.unwrap().name,
        "Телефон мамы"
    );

    // Reissue: new keys, the old profile is useless.
    t.advance(60);
    let re = p.reissue_device(u.id, &a.device.id).await.unwrap();
    assert_ne!(re.link, a.link);
    let re_prof = nyqorix_common::Profile::parse_any(&re.link).unwrap();
    assert_ne!(re_prof.wg_private_key, prof.wg_private_key);
    assert_eq!(re.device.last_profile_at, t.now());
    assert_eq!(re.device.platform, Platform::Nyqorix);
    let re_b = p.reissue_device(u.id, &b.device.id).await.unwrap();
    assert!(re_b.wireguard_conf.is_some(), "platform is kept");

    // Someone else's device does not exist for this user.
    let other = t.user(2002, "Пётр").await;
    for r in [
        p.rename_device(other.id, &a.device.id, "x").await,
        p.delete_device(other.id, &a.device.id).await,
        p.reissue_device(other.id, &a.device.id).await.map(|_| ()),
    ] {
        assert_eq!(r, Err(PortalError::NotFound));
    }

    // Delete = revoke + forget; the slot is free again.
    p.delete_device(u.id, &c.device.id).await.unwrap();
    assert!(t.fake().device(&c.device.id).unwrap().revoked_at.is_some());
    assert_eq!(p.list_devices(u.id).await.unwrap().len(), 2);
    assert_eq!(
        p.delete_device(u.id, &c.device.id).await,
        Err(PortalError::NotFound)
    );
    p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();

    // Long names fit the control plane limit (64 bytes) after the prefix.
    let w = t.user(3003, "Вера").await;
    p.start_trial(w.id).await.unwrap();
    let long = p
        .add_device(w.id, &"ж".repeat(32), Platform::Nyqorix)
        .await
        .unwrap();
    let cp_name = t.fake().device(&long.device.id).unwrap().name;
    assert!(cp_name.len() <= 64 && cp_name.starts_with("3003:ж"));
    assert_eq!(long.device.name, "ж".repeat(32));

    // A control plane failure is reported, and nothing is half-created.
    t.fake().set_unavailable(true);
    assert!(matches!(
        p.add_device(w.id, "", Platform::Nyqorix).await,
        Err(PortalError::Control(_))
    ));
    t.fake().set_unavailable(false);
    assert_eq!(p.list_devices(w.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn admin_device_actions_are_audited() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;
    p.start_trial(u.id).await.unwrap();
    let d = p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();
    assert_eq!(
        p.admin_suspend_device(&u, &d.device.id).await,
        Err(PortalError::Forbidden)
    );
    p.admin_suspend_device(&owner, &d.device.id).await.unwrap();
    let cp = p.admin_user_devices(&owner, u.id).await.unwrap();
    assert!(cp[0].suspended);
    p.admin_resume_device(&owner, &d.device.id).await.unwrap();
    assert!(!t.fake().device(&d.device.id).unwrap().suspended);
    assert_eq!(
        p.admin_resume_device(&owner, "no-such").await,
        Err(PortalError::NotFound)
    );
    p.admin_delete_device(&owner, &d.device.id).await.unwrap();
    assert!(p.list_devices(u.id).await.unwrap().is_empty());
    assert!(matches!(
        p.admin_suspend_device(&owner, &d.device.id).await,
        Err(PortalError::InvalidInput(_))
    ));
    let actions: Vec<String> = p
        .list_audit(1)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|a| a.action)
        .collect();
    for a in ["device.suspend", "device.resume", "device.delete"] {
        assert!(actions.contains(&a.to_string()), "{a}: {actions:?}");
    }
}

#[tokio::test]
async fn stars_topup_precheck_and_idempotent_crediting() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(42, "Иван").await;
    let pay = p
        .create_topup(u.id, Money::rubles(300), Provider::Stars)
        .await
        .unwrap();
    assert_eq!(pay.status, PaymentStatus::Pending);
    assert_eq!(pay.stars, Some(200), "300 ₽ / 1,50 ₽");
    assert_eq!(pay.provider_amount, "200 XTR");
    let inv = p.stars_invoice(&pay).await.unwrap();
    assert_eq!(inv.title, "Пополнение баланса");
    assert_eq!(inv.description, "Nyqorix VPN: +300\u{a0}₽ на баланс");
    assert_eq!((inv.currency.as_str(), inv.prices[0].amount), ("XTR", 200));
    assert_eq!(inv.payload, pay.id);
    assert!(inv.provider_token.is_empty());

    // pre_checkout_query checks.
    p.stars_precheck(&pay.id, 200, "XTR", 42).await.unwrap();
    for (id, total, cur, tg) in [
        (pay.id.as_str(), 199, "XTR", 42),
        (pay.id.as_str(), 200, "USD", 42),
        (pay.id.as_str(), 200, "XTR", 43),
        ("0b4f1a3e-0000-4000-8000-000000000000", 200, "XTR", 42),
        ("not-a-uuid", 200, "XTR", 42),
    ] {
        let e = p.stars_precheck(id, total, cur, tg).await.unwrap_err();
        assert!(!e.user_message().is_empty());
    }

    // A wrong amount is never credited.
    assert!(p
        .mark_paid(Provider::Stars, &pay.id, "ch-1", stars_check(150))
        .await
        .is_err());
    assert!(p
        .mark_paid(Provider::Cryptobot, &pay.id, "1", AmountCheck::Skip)
        .await
        .is_err());
    assert_eq!(
        p.payment(&pay.id).await.unwrap().status,
        PaymentStatus::Pending
    );

    let first = p
        .mark_paid(Provider::Stars, &pay.id, "ch-1", stars_check(200))
        .await
        .unwrap();
    assert!(first.newly_paid);
    assert_eq!(first.credited, Money::rubles(300));
    assert_eq!(first.balance, Money::rubles(300));
    assert_eq!(first.payment.status, PaymentStatus::Paid);
    assert_eq!(first.payment.provider_ref.as_deref(), Some("ch-1"));
    assert_eq!(first.referrer_bonus, None);
    assert_eq!(first.welcome_bonus, None, "no referrer, no welcome bonus");
    // Repeated delivery: nothing more.
    for charge in ["ch-1", "ch-other"] {
        let again = p
            .mark_paid(Provider::Stars, &pay.id, charge, stars_check(200))
            .await
            .unwrap();
        assert!(!again.newly_paid);
        assert_eq!(again.credited, Money::ZERO);
        assert_eq!(again.balance, Money::rubles(300));
    }
    assert!(p.stars_precheck(&pay.id, 200, "XTR", 42).await.is_err());
    assert!(p.stars_invoice(&first.payment).await.is_err());
    assert_eq!(
        notifications(&t, u.id),
        vec![Notification::PaymentPaid {
            amount: Money::rubles(300),
            balance: Money::rubles(300)
        }]
    );

    // Concurrent deliveries of one payment credit it exactly once.
    let pay2 = p
        .create_topup(u.id, Money::rubles(100), Provider::Stars)
        .await
        .unwrap();
    let mut tasks = vec![];
    for _ in 0..8 {
        let app = Arc::clone(&t.app);
        let id = pay2.id.clone();
        tasks.push(tokio::spawn(async move {
            app.portal
                .mark_paid(Provider::Stars, &id, "ch-2", stars_check(67))
                .await
                .unwrap()
                .newly_paid
        }));
    }
    let mut credited = 0;
    for task in tasks {
        if task.await.unwrap() {
            credited += 1;
        }
    }
    assert_eq!(credited, 1);
    assert_eq!(
        p.user_by_id(u.id).await.unwrap().balance,
        Money::rubles(400)
    );

    // An unpaid invoice expires after a day; money that arrives late is
    // still credited.
    let late = p
        .create_topup(u.id, Money::rubles(50), Provider::Stars)
        .await
        .unwrap();
    assert_eq!(late.stars, Some(34));
    t.advance(DAY + 1);
    assert_eq!(t.tick().await.payments_expired, 1);
    assert_eq!(
        p.payment(&late.id).await.unwrap().status,
        PaymentStatus::Expired
    );
    assert!(p.stars_precheck(&late.id, 34, "XTR", 42).await.is_err());
    assert!(
        p.mark_paid(Provider::Stars, &late.id, "ch-3", stars_check(34))
            .await
            .unwrap()
            .newly_paid
    );
    assert_eq!(
        p.user_by_id(u.id).await.unwrap().balance,
        Money::rubles(450)
    );
    let page = p
        .list_payments(&PaymentFilter {
            user_id: Some(u.id),
            status: Some(PaymentStatus::Paid),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.total, 3);
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn topup_limits_and_providers() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    for bad in [Money::rubles(49), Money::rubles(50_001), Money::ZERO] {
        assert!(matches!(
            p.create_topup(u.id, bad, Provider::Stars).await,
            Err(PortalError::InvalidInput(_))
        ));
    }
    assert_eq!(
        p.create_topup(u.id, Money::rubles(100), Provider::Cryptobot)
            .await,
        Err(PortalError::PaymentProviderUnavailable)
    );
    assert!(matches!(
        p.create_topup(u.id, Money::rubles(100), Provider::Manual)
            .await,
        Err(PortalError::InvalidInput(_))
    ));
    for _ in 0..payments::MAX_PENDING_PER_HOUR {
        p.create_topup(u.id, Money::rubles(100), Provider::Stars)
            .await
            .unwrap();
    }
    assert!(matches!(
        p.create_topup(u.id, Money::rubles(100), Provider::Stars)
            .await,
        Err(PortalError::InvalidInput(_))
    ));
    let owner = t.owner().await;
    p.set_blocked(&owner, u.id, true, None).await.unwrap();
    assert_eq!(
        p.create_topup(u.id, Money::rubles(100), Provider::Stars)
            .await,
        Err(PortalError::Blocked)
    );

    let off = TestApp::builder().stars(false).build().await;
    let v = off.user(1, "Вера").await;
    assert_eq!(
        off.portal()
            .create_topup(v.id, Money::rubles(100), Provider::Stars)
            .await,
        Err(PortalError::PaymentProviderUnavailable)
    );
}

#[tokio::test]
async fn referral_bonuses_once_and_never_to_self_or_blocked() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let a = t.user(1, "Анна").await;
    let code = a.ref_code.clone();
    assert_eq!(code.len(), 8);

    let b = t
        .user_with_start(2, "Борис", Some(&format!("ref_{code}")))
        .await;
    assert_eq!(b.referrer_id, Some(a.id));
    // The referrer is set only at creation.
    let other = t.user(3, "Олег").await;
    let b2 = t
        .user_with_start(2, "Борис", Some(&format!("ref_{}", other.ref_code)))
        .await;
    assert_eq!(b2.referrer_id, Some(a.id));
    // Never self (an existing user re-using their own code), never unknown
    // or malformed codes, never a blocked referrer (a bare code from the
    // site cookie works too).
    let a2 = t
        .user_with_start(1, "Анна", Some(&format!("ref_{code}")))
        .await;
    assert_eq!(a2.referrer_id, None);
    assert_eq!(
        t.user_with_start(4, "Г", Some("ref_zzzzzzzz"))
            .await
            .referrer_id,
        None
    );
    assert_eq!(
        t.user_with_start(5, "Д", Some("ref_ABC")).await.referrer_id,
        None
    );
    assert_eq!(
        t.user_with_start(6, "Е", Some(&code)).await.referrer_id,
        Some(a.id)
    );
    p.set_blocked(&owner, other.id, true, None).await.unwrap();
    assert_eq!(
        t.user_with_start(7, "Ж", Some(&format!("ref_{}", other.ref_code)))
            .await
            .referrer_id,
        None
    );

    // First paid top-up: 10 % to the referrer, 50 ₽ welcome bonus.
    let first = t.topup_stars(b.id, Money::rubles(300)).await.unwrap();
    assert_eq!(first.referrer_bonus, Some((a.id, Money::rubles(30))));
    assert_eq!(first.welcome_bonus, Some(Money::rubles(50)));
    assert_eq!(first.balance, Money::rubles(350));
    assert!(p.user_by_id(b.id).await.unwrap().welcome_bonus_paid);
    // Second: referral bonus again (floor), no welcome bonus.
    let second = t
        .topup_stars(b.id, Money::from_minor(33_333))
        .await
        .unwrap();
    assert_eq!(
        second.referrer_bonus,
        Some((a.id, Money::from_minor(3_333)))
    );
    assert_eq!(second.welcome_bonus, None);
    // Manual credit: no bonuses.
    t.credit(b.id, Money::rubles(1000)).await;
    assert_eq!(
        p.user_by_id(a.id).await.unwrap().balance,
        Money::from_minor(3000 + 3333)
    );
    let n = notifications(&t, a.id);
    assert_eq!(
        n[0],
        Notification::ReferralBonus {
            amount: Money::rubles(30),
            from_name: "Борис".into()
        }
    );
    assert_eq!(n.len(), 2);

    let stats = p.referral_stats(a.id).await.unwrap();
    assert_eq!(stats.link_code, code);
    assert_eq!((stats.invited, stats.paid), (2, 1));
    assert_eq!(stats.earned, Money::from_minor(6_333));

    // A blocked referrer gets nothing; referral_percent = 0 switches it off.
    let c = t.user(6, "Е").await;
    p.set_blocked(&owner, a.id, true, None).await.unwrap();
    assert_eq!(
        t.topup_stars(c.id, Money::rubles(100))
            .await
            .unwrap()
            .referrer_bonus,
        None
    );
    p.set_blocked(&owner, a.id, false, None).await.unwrap();
    p.admin_update_settings(&owner, &patch(json!({"referral_percent": 0})))
        .await
        .unwrap();
    assert_eq!(
        t.topup_stars(c.id, Money::rubles(100))
            .await
            .unwrap()
            .referrer_bonus,
        None
    );
    assert_eq!(p.referral_stats(9999).await, Err(PortalError::NotFound));
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn refunds_debit_the_balance_once() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(42, "Иван").await;
    let paid = t.topup_stars(u.id, Money::rubles(300)).await.unwrap();
    p.buy(u.id, "standard", 1).await.unwrap();
    assert_eq!(
        p.admin_refund(&u, &paid.payment.id).await,
        Err(PortalError::Forbidden)
    );
    let r = p.admin_refund(&owner, &paid.payment.id).await.unwrap();
    assert_eq!(r.status, PaymentStatus::Refunded);
    assert!(r.refunded_at.is_some());
    assert_eq!(
        p.user_by_id(u.id).await.unwrap().balance,
        Money::rubles(-199),
        "may go negative"
    );
    let call = t.telegram.last_call("refundStarPayment").unwrap();
    assert_eq!(call.params["user_id"], 42);
    assert_eq!(
        call.params["telegram_payment_charge_id"],
        paid.payment.provider_ref.clone().unwrap()
    );
    assert!(matches!(
        p.admin_refund(&owner, &paid.payment.id).await,
        Err(PortalError::InvalidInput(_))
    ));
    assert!(
        !p.mark_paid(Provider::Stars, &paid.payment.id, "again", stars_check(200))
            .await
            .unwrap()
            .newly_paid
    );
    assert_eq!(
        notifications(&t, u.id).last(),
        Some(&Notification::Refund {
            amount: Money::rubles(300)
        })
    );
    assert_eq!(
        p.list_audit(1).await.unwrap().items[0].action,
        "payment.refund"
    );

    // Telegram refuses: nothing changes.
    let paid2 = t.topup_stars(u.id, Money::rubles(100)).await.unwrap();
    t.telegram.fail_next(
        "refundStarPayment",
        400,
        "Bad Request: CHARGE_ALREADY_REFUNDED",
        None,
    );
    let e = p.admin_refund(&owner, &paid2.payment.id).await.unwrap_err();
    assert!(e.user_message().contains("CHARGE_ALREADY_REFUNDED"));
    assert_eq!(
        p.payment(&paid2.payment.id).await.unwrap().status,
        PaymentStatus::Paid
    );
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn cryptobot_invoice_webhook_polling_and_expiry() {
    let t = TestApp::builder().cryptobot(true).build().await;
    let p = t.portal();
    let cb = t.cryptobot.clone().unwrap();
    let u = t.user(42, "Иван").await;

    let pay = p
        .create_topup(u.id, Money::rubles(300), Provider::Cryptobot)
        .await
        .unwrap();
    assert!(pay.pay_url.as_deref().unwrap().starts_with("https://t.me/"));
    assert_eq!(pay.provider_amount, "300.00 RUB");
    let req = cb.last_create().unwrap();
    assert_eq!(req["currency_type"], "fiat");
    assert_eq!(req["fiat"], "RUB");
    assert_eq!(req["amount"], "300.00");
    assert_eq!(req["accepted_assets"], "USDT,TON");
    assert_eq!(req["payload"], pay.id.as_str());
    assert_eq!(req["expires_in"], 3600);
    let invoice_id: i64 = pay.provider_ref.as_deref().unwrap().parse().unwrap();

    // Webhook: a wrong signature is refused, a right one credits once.
    cb.mark_paid(invoice_id, "USDT", "3.21");
    let (body, sig) = cb.webhook_paid(invoice_id);
    assert_eq!(
        p.cryptobot_webhook(&body, &"0".repeat(64)).await,
        Err(PortalError::Forbidden)
    );
    let mut tampered = body.clone();
    let i = tampered.len() - 2;
    tampered[i] ^= 1;
    assert_eq!(
        p.cryptobot_webhook(&tampered, &sig).await,
        Err(PortalError::Forbidden)
    );
    let out = p.cryptobot_webhook(&body, &sig).await.unwrap().unwrap();
    assert!(out.newly_paid);
    assert_eq!(out.balance, Money::rubles(300));
    assert_eq!(
        p.payment(&pay.id).await.unwrap().provider_amount,
        "3.21 USDT"
    );
    let again = p.cryptobot_webhook(&body, &sig).await.unwrap().unwrap();
    assert!(!again.newly_paid);

    // Polling (no webhook configured).
    let pay2 = p
        .create_topup(u.id, Money::rubles(500), Provider::Cryptobot)
        .await
        .unwrap();
    let id2: i64 = pay2.provider_ref.as_deref().unwrap().parse().unwrap();
    assert_eq!(t.tick().await.cryptobot_paid, 0);
    cb.mark_paid(id2, "TON", "1.5");
    assert_eq!(t.tick().await.cryptobot_paid, 1);
    assert_eq!(t.tick().await.cryptobot_paid, 0);
    assert_eq!(
        p.user_by_id(u.id).await.unwrap().balance,
        Money::rubles(800)
    );

    // Expired invoices expire the payment.
    let pay3 = p
        .create_topup(u.id, Money::rubles(100), Provider::Cryptobot)
        .await
        .unwrap();
    cb.mark_expired(pay3.provider_ref.as_deref().unwrap().parse().unwrap());
    t.tick().await;
    assert_eq!(
        p.payment(&pay3.id).await.unwrap().status,
        PaymentStatus::Expired
    );

    // A paid invoice for a different amount is not credited.
    let pay4 = p
        .create_topup(u.id, Money::rubles(100), Provider::Cryptobot)
        .await
        .unwrap();
    let mut forged = cb
        .invoice(pay4.provider_ref.as_deref().unwrap().parse().unwrap())
        .unwrap();
    forged.status = "paid".into();
    forged.amount = "1.00".into();
    assert!(p.apply_cryptobot_invoice(&forged).await.is_err());
    assert_eq!(
        p.payment(&pay4.id).await.unwrap().status,
        PaymentStatus::Pending
    );

    // createInvoice failure → provider unavailable, payment failed.
    cb.fail_next("createInvoice", 500, "INTERNAL_ERROR");
    assert_eq!(
        p.create_topup(u.id, Money::rubles(100), Provider::Cryptobot)
            .await,
        Err(PortalError::PaymentProviderUnavailable)
    );
    let failed = p
        .list_payments(&PaymentFilter {
            status: Some(PaymentStatus::Failed),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(failed.total, 1);
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn login_tokens_are_hashed_single_use_and_expire() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;

    let raw = p.create_login_token(u.id, LoginPurpose::Lk).await.unwrap();
    assert_eq!(raw.len(), 43);
    let stored: Vec<String> = p
        .db()
        .with(|c| {
            let mut st = c.prepare("SELECT token_hash FROM login_tokens")?;
            let v = st
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(v)
        })
        .unwrap();
    assert_eq!(stored, vec![crate::util::sha256_hex(raw.as_bytes())]);

    // Wrong purpose does not use it up.
    assert!(p
        .consume_login_token(&raw, LoginPurpose::Admin)
        .await
        .is_err());
    assert_eq!(
        p.consume_login_token(&raw, LoginPurpose::Lk)
            .await
            .unwrap()
            .id,
        u.id
    );
    let e = p
        .consume_login_token(&raw, LoginPurpose::Lk)
        .await
        .unwrap_err();
    assert!(e.user_message().contains("недействительна"));

    let old = p.create_login_token(u.id, LoginPurpose::Lk).await.unwrap();
    t.advance(601);
    assert!(p.consume_login_token(&old, LoginPurpose::Lk).await.is_err());
    for junk in ["", "x", &"a".repeat(200)] {
        assert!(p.consume_login_token(junk, LoginPurpose::Lk).await.is_err());
    }

    assert_eq!(
        p.create_login_token(u.id, LoginPurpose::Admin).await,
        Err(PortalError::Forbidden)
    );
    let adm = p
        .create_login_token(owner.id, LoginPurpose::Admin)
        .await
        .unwrap();
    assert_eq!(
        p.consume_login_token(&adm, LoginPurpose::Admin)
            .await
            .unwrap()
            .id,
        owner.id
    );

    // Blocked after the link was issued: refused.
    let pending = p.create_login_token(u.id, LoginPurpose::Lk).await.unwrap();
    p.set_blocked(&owner, u.id, true, None).await.unwrap();
    assert_eq!(
        p.consume_login_token(&pending, LoginPurpose::Lk).await,
        Err(PortalError::Blocked)
    );
    assert_eq!(
        p.create_login_token(u.id, LoginPurpose::Lk).await,
        Err(PortalError::Blocked)
    );
}

#[tokio::test]
async fn sessions_are_hashed_have_csrf_and_expire() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;

    let (raw, csrf) = p
        .create_session(u.id, false, Some("203.0.113.5"), Some("Firefox"))
        .await
        .unwrap();
    assert_eq!(raw.len(), 43);
    assert_ne!(raw, csrf);
    let info = p.session(&raw).await.unwrap().unwrap();
    assert_eq!((info.user.id, info.admin), (u.id, false));
    assert_eq!(info.csrf, csrf);
    assert!(info.check_csrf(&csrf));
    assert!(!info.check_csrf("") && !info.check_csrf("x") && !info.check_csrf(&raw));
    assert_eq!(info.expires_at, t.now() + 30 * DAY);
    let hashes: Vec<String> = p
        .db()
        .with(|c| {
            let mut st = c.prepare("SELECT id_hash FROM sessions")?;
            let v = st
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(v)
        })
        .unwrap();
    assert_eq!(hashes, vec![crate::util::sha256_hex(raw.as_bytes())]);
    assert_eq!(p.session("wrong").await.unwrap(), None);
    assert_eq!(p.session("").await.unwrap(), None);

    // Admin sessions: admins only, 12 hours.
    assert_eq!(
        p.create_session(u.id, true, None, None).await,
        Err(PortalError::Forbidden)
    );
    let (adm, _) = p.create_session(owner.id, true, None, None).await.unwrap();
    assert!(p.session(&adm).await.unwrap().unwrap().admin);
    t.advance(12 * 3600 - 1);
    assert!(p.session(&adm).await.unwrap().is_some());
    t.advance(2);
    assert!(p.session(&adm).await.unwrap().is_none());
    assert!(p.session(&raw).await.unwrap().is_some());

    // An appointed admin loses admin sessions when the right is taken away.
    assert_eq!(
        p.set_admin(&u, u.id, true).await,
        Err(PortalError::Forbidden)
    );
    p.set_admin(&owner, u.id, true).await.unwrap();
    let u = p.user_by_id(u.id).await.unwrap();
    assert!(p.is_admin(&u) && !p.is_owner(&u));
    let (uadm, _) = p.create_session(u.id, true, None, None).await.unwrap();
    p.set_admin(&owner, u.id, false).await.unwrap();
    assert!(p.session(&uadm).await.unwrap().is_none());
    assert!(p.session(&raw).await.unwrap().is_some());

    p.destroy_session(&raw).await.unwrap();
    assert!(p.session(&raw).await.unwrap().is_none());

    // 30 days for ordinary sessions; blocking ends all of them.
    let (s2, _) = p.create_session(u.id, false, None, None).await.unwrap();
    t.advance(30 * DAY);
    assert!(p.session(&s2).await.unwrap().is_none());
    let (s3, _) = p.create_session(u.id, false, None, None).await.unwrap();
    p.set_blocked(&owner, u.id, true, Some("тест"))
        .await
        .unwrap();
    assert!(p.session(&s3).await.unwrap().is_none());
    assert_eq!(
        p.create_session(u.id, false, None, None).await,
        Err(PortalError::Blocked)
    );
    // Expired rows are cleaned up by the scheduler.
    let (_s4, _) = p.create_session(owner.id, false, None, None).await.unwrap();
    t.advance(31 * DAY);
    assert!(t.tick().await.cleaned >= 1);
    let left: i64 = p
        .db()
        .with(|c| c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn blocking_suspends_devices_and_unblocking_resumes_them() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;
    t.subscribe(u.id, "standard", 1).await;
    let d1 = p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();
    let d2 = p.add_device(u.id, "", Platform::Wireguard).await.unwrap();

    assert_eq!(
        p.set_blocked(&u, u.id, true, None).await,
        Err(PortalError::Forbidden)
    );
    assert!(matches!(
        p.set_blocked(&owner, owner.id, true, None).await,
        Err(PortalError::InvalidInput(_))
    ));
    p.set_blocked(&owner, u.id, true, Some("нарушение правил"))
        .await
        .unwrap();
    let blocked = p.user_by_id(u.id).await.unwrap();
    assert!(blocked.blocked);
    assert_eq!(blocked.blocked_reason.as_deref(), Some("нарушение правил"));
    for d in [&d1, &d2] {
        let cp = t.fake().device(&d.device.id).unwrap();
        assert!(cp.suspended);
        assert_eq!(cp.suspend_reason.as_deref(), Some(SUSPEND_REASON_BLOCKED));
    }
    assert!(p
        .list_devices(u.id)
        .await
        .unwrap()
        .iter()
        .all(|d| d.suspended));
    assert_eq!(p.buy(u.id, "standard", 1).await, Err(PortalError::Blocked));
    assert_eq!(
        p.add_device(u.id, "", Platform::Nyqorix).await.unwrap_err(),
        PortalError::Blocked
    );
    assert!(!p.is_admin(&blocked));

    p.set_blocked(&owner, u.id, false, None).await.unwrap();
    assert!(!p.user_by_id(u.id).await.unwrap().blocked);
    assert!(t
        .fake()
        .active_devices_of("tg:1")
        .iter()
        .all(|d| !d.suspended));
    let actions: Vec<String> = p
        .list_audit(1)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|a| a.action)
        .collect();
    assert!(actions.contains(&"user.block".into()) && actions.contains(&"user.unblock".into()));
}

#[tokio::test]
async fn registration_can_be_closed_and_users_are_searchable() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let (u, created) = p
        .upsert_tg_user(
            &TgUser {
                id: 5,
                username: Some("ivan_k".into()),
                first_name: "Иван\u{0007}".into(),
                last_name: Some("Кузнецов".into()),
            },
            None,
        )
        .await
        .unwrap();
    assert!(created);
    assert_eq!(
        u.first_name.as_deref(),
        Some("Иван"),
        "control characters dropped"
    );
    assert_eq!(u.display_name(), "Иван Кузнецов");
    let (again, created) = p
        .upsert_tg_user(
            &TgUser {
                id: 5,
                username: Some("ivan_new".into()),
                first_name: "Иван".into(),
                last_name: None,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(
        (again.id, again.username.as_deref()),
        (u.id, Some("ivan_new"))
    );
    assert!(p
        .upsert_tg_user(
            &TgUser {
                id: 0,
                username: None,
                first_name: "x".into(),
                last_name: None
            },
            None
        )
        .await
        .is_err());

    p.admin_update_settings(&owner, &patch(json!({"registration_open": false})))
        .await
        .unwrap();
    let newcomer = TgUser {
        id: 6,
        username: None,
        first_name: "Новый".into(),
        last_name: None,
    };
    assert_eq!(
        p.upsert_tg_user(&newcomer, None).await,
        Err(PortalError::RegistrationClosed)
    );
    assert!(p
        .upsert_tg_user(&newcomer, None)
        .await
        .unwrap_err()
        .user_message()
        .contains("закрыта"));
    // Existing users and owners still get in.
    t.user(5, "Иван").await;
    let other_owner = TestApp::builder().owners(&[77]).build().await;
    other_owner
        .portal()
        .admin_update_settings(
            &other_owner.owner().await,
            &patch(json!({"registration_open": false})),
        )
        .await
        .unwrap();
    assert_eq!(other_owner.owner().await.tg_id, 77);

    // Search: by tg id, username, name; paged.
    assert_eq!(p.search_users("5", 1).await.unwrap().items[0].id, u.id);
    // t.user() refreshed the profile: the username is now user5.
    assert_eq!(p.search_users("@USER5", 1).await.unwrap().total, 1);
    assert_eq!(p.search_users("ivan_new", 1).await.unwrap().total, 0);
    assert_eq!(p.search_users("иван", 1).await.unwrap().total, 1);
    assert_eq!(p.search_users("ИВАН", 1).await.unwrap().total, 1);
    assert_eq!(
        p.search_users("%", 1).await.unwrap().total,
        0,
        "LIKE is escaped"
    );
    assert_eq!(p.search_users("", 1).await.unwrap().total, 2);
    assert_eq!(p.user_by_tg(5).await.unwrap().id, u.id);
    assert_eq!(p.user_by_tg(404).await, Err(PortalError::NotFound));
}

#[tokio::test]
async fn outbox_deletes_and_broadcasts() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;
    let v = t.user(2, "Вера").await;

    let id1 = p
        .enqueue(u.id, &Notification::DevicesResumed {})
        .await
        .unwrap();
    p.enqueue(v.id, &Notification::SubExpired {}).await.unwrap();
    assert_eq!(
        p.admin_message_user(&u, v.id, "привет").await,
        Err(PortalError::Forbidden)
    );
    assert!(p.admin_message_user(&owner, v.id, "  ").await.is_err());
    p.admin_message_user(&owner, v.id, "Здравствуйте!")
        .await
        .unwrap();
    let batch = p.next_batch(10).await.unwrap();
    assert_eq!(batch.len(), 3);
    assert_eq!((batch[0].id, batch[0].tg_id), (id1, 1));
    assert_eq!(
        batch[2].notification,
        Notification::AdminMessage {
            text: "Здравствуйте!".into()
        }
    );
    p.mark_sent(id1).await.unwrap();
    p.mark_failed(batch[1].id, "timeout", false).await.unwrap();
    let batch = p.next_batch(10).await.unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].attempts, 1);
    p.mark_failed(batch[0].id, "Forbidden: bot was blocked", true)
        .await
        .unwrap();
    assert_eq!(p.next_batch(10).await.unwrap().len(), 1);
    // Users who blocked the bot are skipped.
    p.set_bot_blocked(v.id, true).await.unwrap();
    assert!(p.next_batch(10).await.unwrap().is_empty());
    p.set_bot_blocked(v.id, false).await.unwrap();
    // Undecodable rows are given up instead of blocking the queue.
    p.db()
        .with(|c| {
            c.execute(
                "INSERT INTO outbox (user_id, kind, payload, created_at) VALUES (?1, 'nope', '{}', 0)",
                [u.id],
            )
        })
        .unwrap();
    assert_eq!(p.next_batch(10).await.unwrap().len(), 1);
    assert_eq!(p.next_batch(10).await.unwrap().len(), 1);

    // Scheduled deletions of messages with keys.
    p.schedule_delete(1, 10, t.now() + 900).await.unwrap();
    p.schedule_delete(1, 11, t.now() + 60).await.unwrap();
    assert!(p.due_deletes(t.now(), 10).await.unwrap().is_empty());
    t.advance(900);
    assert_eq!(
        p.due_deletes(t.now(), 10).await.unwrap(),
        vec![(1, 11), (1, 10)]
    );
    p.remove_scheduled_delete(1, 11).await.unwrap();
    assert_eq!(p.due_deletes(t.now(), 10).await.unwrap(), vec![(1, 10)]);

    // Broadcasts: resumable by cursor, cancellable.
    let b = p.create_broadcast(&owner, "Новости").await.unwrap();
    assert_eq!((b.status, b.total), (BroadcastStatus::Queued, 3));
    assert_eq!(p.active_broadcast().await.unwrap().unwrap().id, b.id);
    let first = p.broadcast_recipients(0, 2).await.unwrap();
    assert_eq!(first.len(), 2);
    p.broadcast_progress(b.id, first[1].0, 2, 0).await.unwrap();
    let rest = p.broadcast_recipients(first[1].0, 10).await.unwrap();
    assert_eq!(rest.len(), 1);
    p.broadcast_progress(b.id, rest[0].0, 0, 1).await.unwrap();
    p.finish_broadcast(b.id).await.unwrap();
    let done = p.broadcast(b.id).await.unwrap();
    assert_eq!(
        (done.status, done.sent, done.failed),
        (BroadcastStatus::Done, 2, 1)
    );
    let c = p.create_broadcast(&owner, "Ещё").await.unwrap();
    p.cancel_broadcast(&owner, c.id).await.unwrap();
    assert_eq!(
        p.cancel_broadcast(&owner, c.id).await,
        Err(PortalError::NotFound)
    );
    p.broadcast_progress(c.id, 99, 5, 0).await.unwrap();
    assert_eq!(
        p.broadcast(c.id).await.unwrap().sent,
        0,
        "cancelled stays cancelled"
    );
    assert!(p.active_broadcast().await.unwrap().is_none());
    assert_eq!(p.list_broadcasts(10).await.unwrap().len(), 2);
}

#[tokio::test]
async fn settings_are_validated_cached_and_audited() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;
    assert_eq!(p.settings().await.unwrap(), Settings::default());
    assert_eq!(
        p.admin_update_settings(&u, &patch(json!({"trial_days": 1})))
            .await,
        Err(PortalError::Forbidden)
    );
    for bad in [
        json!({"no_such_key": 1}),
        json!({"referral_percent": 80}),
        json!({"trial_days": "три"}),
        json!({"topup_amounts_minor": []}),
    ] {
        assert!(matches!(
            p.admin_update_settings(&owner, &patch(bad)).await,
            Err(PortalError::InvalidInput(_))
        ));
    }
    let s = p
        .admin_update_settings(
            &owner,
            &patch(json!({"trial_days": 7, "support_contact": "@help", "stars_rate_minor": 100})),
        )
        .await
        .unwrap();
    assert_eq!((s.trial_days, s.support_contact.as_str()), (7, "@help"));
    assert_eq!(p.settings().await.unwrap(), s);
    let stored: String = p
        .db()
        .with(|c| {
            c.query_row(
                "SELECT value FROM settings WHERE key = 'trial_days'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(stored, "7");
    let a = &p.list_audit(1).await.unwrap().items[0];
    assert_eq!(a.action, "settings.update");
    assert_eq!(
        a.details.as_deref(),
        Some("stars_rate_minor, support_contact, trial_days")
    );
    // The new star rate applies to new invoices.
    let pay = p
        .create_topup(u.id, Money::rubles(300), Provider::Stars)
        .await
        .unwrap();
    assert_eq!(pay.stars, Some(300));
    // No change, no audit row.
    let before = p.list_audit(1).await.unwrap().total;
    p.admin_update_settings(&owner, &patch(json!({"trial_days": 7})))
        .await
        .unwrap();
    assert_eq!(p.list_audit(1).await.unwrap().total, before);
}

#[tokio::test]
async fn metrics_samples_series_dashboard_and_retention() {
    let t = TestApp::start().await;
    let p = t.portal();
    let fake = t.fake();
    fake.set_server_seen(FAKE_SERVER_ID, Some(t.now() - 30));
    fake.add_fake_server("ams-1", "Amsterdam", "198.51.100.7");
    fake.set_server_seen("ams-1", Some(t.now() - 600));
    fake.add_session(FAKE_SERVER_ID, "dev-1", 1000, 2000);
    fake.add_session(FAKE_SERVER_ID, "dev-2", 10, 20);

    let u = t.user(1, "Иван").await;
    let v = t.user(2, "Вера").await;
    t.topup_stars(u.id, Money::rubles(300)).await.unwrap();
    t.credit(v.id, Money::rubles(1000)).await;
    p.buy(v.id, "standard", 1).await.unwrap();
    p.start_trial(u.id).await.unwrap();

    let t0 = t.now();
    let r = t.tick().await;
    assert_eq!(r.metrics_sampled, Some(2), "{r:?}");
    assert_eq!(t.tick().await.metrics_sampled, None, "once a minute");
    let fra = p.server_series(FAKE_SERVER_ID, 0).await.unwrap();
    assert_eq!(fra.len(), 1);
    assert_eq!(fra[0].ts, t0 - t0.rem_euclid(60));
    assert_eq!(
        (
            fra[0].online,
            fra[0].sessions,
            fra[0].rx_bytes,
            fra[0].tx_bytes
        ),
        (1, 2, 1010, 2020)
    );
    assert_eq!(p.server_series("ams-1", 0).await.unwrap()[0].online, 0);

    t.advance(60);
    fake.clear_sessions();
    t.tick().await;
    let total = p.total_series(0).await.unwrap();
    assert_eq!(total.len(), 2);
    assert_eq!((total[0].sessions, total[1].sessions), (2, 0));

    let d = p.dashboard_stats().await.unwrap();
    assert_eq!(d.users_total, 3, "two users and the owner");
    assert_eq!(d.users_new_7d, 3);
    assert_eq!((d.active_subs, d.trial_subs), (2, 1));
    assert_eq!(d.revenue_30d, Money::rubles(300), "paid top-ups only");
    assert_eq!(d.revenue_by_day.len(), 30);
    assert_eq!(d.revenue_by_day[29].1, Money::rubles(300));
    assert_eq!(
        d.revenue_by_day.iter().map(|(_, m)| *m).sum::<Money>(),
        Money::rubles(300)
    );
    assert_eq!(d.balances_total, Money::rubles(300 + 1000 - 199));
    assert_eq!(
        (d.servers_online, d.servers_total, d.online_sessions),
        (1, 2, 0)
    );

    let servers = p.list_servers().await.unwrap();
    assert_eq!(servers.len(), 2);
    assert!(servers[0].online && !servers[1].online);
    assert!(matches!(p.server("nope").await, Err(PortalError::NotFound)));

    // Kept for 30 days.
    t.advance(31 * DAY);
    t.tick().await;
    let fra = p.server_series(FAKE_SERVER_ID, 0).await.unwrap();
    assert_eq!(fra.len(), 1, "old samples pruned");
    assert_eq!(p.dashboard_stats().await.unwrap().revenue_30d, Money::ZERO);
}

#[tokio::test]
async fn server_management_passthrough() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;
    let new = |id: &str| crate::control::NewServer {
        id: id.into(),
        name: "Amsterdam".into(),
        host: "198.51.100.7".into(),
        country: Some("NL".into()),
    };
    assert_eq!(
        p.add_server(&u, new("ams-1")).await,
        Err(PortalError::Forbidden)
    );
    for bad in [
        new("bad id!"),
        crate::control::NewServer {
            host: "not a host".into(),
            ..new("ams-1")
        },
        crate::control::NewServer {
            country: Some("nl".into()),
            ..new("ams-1")
        },
    ] {
        assert!(matches!(
            p.add_server(&owner, bad).await,
            Err(PortalError::InvalidInput(_))
        ));
    }
    let token = p.add_server(&owner, new("ams-1")).await.unwrap();
    assert_eq!(token.len(), 64);
    let audit = p.list_audit(1).await.unwrap();
    assert_eq!(audit.items[0].action, "server.add");
    assert!(
        audit
            .items
            .iter()
            .all(|a| !a.details.clone().unwrap_or_default().contains(&token)),
        "the node token is never stored"
    );
    assert!(matches!(
        p.add_server(&owner, new("ams-1")).await,
        Err(PortalError::InvalidInput(_))
    ));
    p.set_server_enabled(&owner, "ams-1", false).await.unwrap();
    assert!(!p.server("ams-1").await.unwrap().server.enabled);
    let rotated = p.rotate_server_token(&owner, "ams-1").await.unwrap();
    assert_ne!(rotated, token);
    assert_eq!(
        p.rotate_server_token(&owner, "zzz").await,
        Err(PortalError::NotFound)
    );
    t.tick().await;
    p.remove_server(&owner, "ams-1").await.unwrap();
    assert!(p.server_series("ams-1", 0).await.unwrap().is_empty());
    assert_eq!(
        p.remove_server(&owner, "ams-1").await,
        Err(PortalError::NotFound)
    );
    assert_eq!(p.control_status().await.unwrap().servers, 1);
    assert!(p.list_sessions().await.unwrap().is_empty());
    assert!(!p.control_audit(10).await.unwrap().is_empty());
}

#[tokio::test]
async fn ledger_invariant_detects_a_tampered_balance() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    t.credit(u.id, Money::rubles(10)).await;
    assert_ledger_ok(&t).await;
    p.db()
        .with(|c| c.execute("UPDATE users SET balance_minor = 5 WHERE id = ?1", [u.id]))
        .unwrap();
    assert_eq!(
        p.check_ledger_invariant().await.unwrap(),
        vec![LedgerMismatch {
            user_id: u.id,
            cached: Money::from_minor(5),
            ledger_sum: Money::rubles(10)
        }]
    );
    let owner = t.owner().await;
    assert!(p
        .admin_adjust_balance(&owner, u.id, Money::ZERO, "x")
        .await
        .is_err());
    assert!(p
        .admin_adjust_balance(&owner, u.id, Money::rubles(1), " ")
        .await
        .is_err());
    assert_eq!(
        p.admin_adjust_balance(&u, u.id, Money::rubles(1), "x")
            .await,
        Err(PortalError::Forbidden)
    );
}

#[tokio::test]
async fn scheduler_cleanup_and_kv() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    p.kv_set("bot_offset", "77").await.unwrap();
    assert_eq!(p.kv_get("bot_offset").await.unwrap().as_deref(), Some("77"));
    p.kv_delete("bot_offset").await.unwrap();
    assert_eq!(p.kv_get("bot_offset").await.unwrap(), None);

    let id = p.enqueue(u.id, &Notification::SubExpired {}).await.unwrap();
    p.mark_sent(id).await.unwrap();
    p.create_login_token(u.id, LoginPurpose::Lk).await.unwrap();
    p.schedule_delete(1, 5, t.now()).await.unwrap();
    let r = t.tick().await;
    assert!(r.errors.is_empty(), "{r:?}");
    t.advance(31 * DAY);
    let r = t.tick().await;
    assert!(r.cleaned >= 3, "{r:?}");
    let counts: (i64, i64, i64) = p
        .db()
        .with(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM login_tokens", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM scheduled_deletes", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
}

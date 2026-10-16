//! Billing rules of design §6 through the [`Portal`] facade: trial,
//! purchase and renewal, proration of upgrades, downgrade refusal,
//! auto-renewal, expiry → suspension → resumption, reminders, grants by an
//! administrator, plan edits. Every scenario ends with the ledger
//! invariant (cached balance = sum of the ledger).

use serde_json::{json, Map, Value};

use super::billing::{SUSPEND_REASON_ADMIN, SUSPEND_REASON_EXPIRED};
use super::*;
use crate::money::Money;
use crate::testing::TestApp;
use crate::util::DAY;

const MONTH: i64 = 30 * DAY;

pub(super) fn patch(v: Value) -> Map<String, Value> {
    v.as_object().expect("a JSON object").clone()
}

/// All notifications queued for a user (sent or not), oldest first.
pub(super) fn notifications(t: &TestApp, user_id: i64) -> Vec<Notification> {
    t.portal()
        .db()
        .with(|c| {
            let mut st =
                c.prepare("SELECT kind, payload FROM outbox WHERE user_id = ?1 ORDER BY id")?;
            let v = st
                .query_map([user_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(v)
        })
        .unwrap()
        .into_iter()
        .map(|(k, p)| Notification::from_parts(&k, &p).expect("decodable"))
        .collect()
}

pub(super) async fn assert_ledger_ok(t: &TestApp) {
    assert_eq!(t.portal().check_ledger_invariant().await.unwrap(), vec![]);
}

#[tokio::test]
async fn trial_once_per_user_and_configurable() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    let o = p.account_overview(u.id).await.unwrap();
    assert!(o.trial_available);
    assert!(o.subscription.is_none());

    let out = p.start_trial(u.id).await.unwrap();
    assert_eq!(out.kind, PurchaseKind::Trial);
    assert_eq!(out.plan, "standard");
    assert_eq!(out.price, Money::ZERO);
    assert_eq!(out.expires_at, t.now() + 3 * DAY);
    let o = p.account_overview(u.id).await.unwrap();
    let s = o.subscription.unwrap();
    assert!(s.active && s.is_trial);
    assert_eq!((s.days_left, s.devices_limit), (3, 3));
    assert_eq!(s.plan_name, "Стандарт");
    assert!(!o.trial_available);
    assert_eq!(p.start_trial(u.id).await, Err(PortalError::TrialUsed));
    // Still used after it ends.
    t.advance(4 * DAY);
    assert_eq!(p.start_trial(u.id).await, Err(PortalError::TrialUsed));

    // A paying user has no trial.
    let payer = t.user(2, "Пётр").await;
    t.subscribe(payer.id, "standard", 1).await;
    assert!(!p.account_overview(payer.id).await.unwrap().trial_available);
    assert_eq!(p.start_trial(payer.id).await, Err(PortalError::TrialUsed));

    // trial_days = 0 switches it off.
    let owner = t.owner().await;
    p.admin_update_settings(&owner, &patch(json!({"trial_days": 0})))
        .await
        .unwrap();
    let late = t.user(3, "Анна").await;
    assert!(!p.account_overview(late.id).await.unwrap().trial_available);
    assert_eq!(
        p.start_trial(late.id).await,
        Err(PortalError::TrialDisabled)
    );
    p.admin_update_settings(&owner, &patch(json!({"trial_days": 7})))
        .await
        .unwrap();
    assert_eq!(
        p.start_trial(late.id).await.unwrap().expires_at,
        t.now() + 7 * DAY
    );

    // Blocked users get nothing.
    let b = t.user(4, "Зло").await;
    p.set_blocked(&owner, b.id, true, Some("спам"))
        .await
        .unwrap();
    assert_eq!(p.start_trial(b.id).await, Err(PortalError::Blocked));
    assert_eq!(p.start_trial(9999).await, Err(PortalError::NotFound));
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn buy_needs_money_and_renewal_extends_the_term() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    t.credit(u.id, Money::rubles(150)).await;

    let q = p.quote_buy(u.id, "standard", 1).await.unwrap();
    assert_eq!(q.kind, QuoteKind::New);
    assert_eq!(q.price, Money::rubles(199));
    assert_eq!(q.balance_after, Money::rubles(-49));
    assert!(!q.affordable());
    assert_eq!(
        p.buy(u.id, "standard", 1).await,
        Err(PortalError::InsufficientFunds {
            missing: Money::rubles(49)
        })
    );
    assert!(
        p.subscription(u.id).await.unwrap().is_none(),
        "nothing charged"
    );

    t.credit(u.id, Money::rubles(1000)).await;
    let t0 = t.now();
    let a = p.buy(u.id, "standard", 1).await.unwrap();
    assert_eq!(a.kind, PurchaseKind::New);
    assert_eq!(a.expires_at, t0 + MONTH);
    assert_eq!(a.balance, Money::rubles(951));

    t.advance(5 * DAY);
    let q = p.quote_buy(u.id, "standard", 3).await.unwrap();
    assert_eq!(q.kind, QuoteKind::Renew);
    assert_eq!(q.starts_at, t0 + MONTH);
    let b = p.buy(u.id, "standard", 3).await.unwrap();
    assert_eq!(b.kind, PurchaseKind::Renew);
    assert_eq!(
        b.expires_at,
        t0 + 4 * MONTH,
        "+3·30 days on top of the term"
    );
    assert_eq!(b.price, Money::rubles(549));
    assert_eq!(b.balance, Money::rubles(402));

    // Unknown plan or term.
    assert!(matches!(
        p.quote_buy(u.id, "standard", 2).await,
        Err(PortalError::InvalidInput(_))
    ));
    assert!(matches!(
        p.buy(u.id, "gold", 1).await,
        Err(PortalError::InvalidInput(_))
    ));

    // After expiry a purchase starts now, any plan.
    t.advance(4 * MONTH);
    t.credit(u.id, Money::rubles(1000)).await;
    let c = p.buy(u.id, "premium", 1).await.unwrap();
    assert_eq!(c.kind, PurchaseKind::New);
    assert_eq!(c.expires_at, t.now() + MONTH);

    let hist = p.list_purchases(u.id, 10).await.unwrap();
    assert_eq!(
        hist.iter().map(|h| h.kind).collect::<Vec<_>>(),
        vec![PurchaseKind::New, PurchaseKind::Renew, PurchaseKind::New]
    );
    let ledger = p.ledger(u.id, 100).await.unwrap();
    let purchases: Vec<Money> = ledger
        .iter()
        .filter(|l| l.kind == LedgerKind::Purchase)
        .map(|l| l.delta)
        .collect();
    assert_eq!(
        purchases,
        vec![
            Money::rubles(-299),
            Money::rubles(-549),
            Money::rubles(-199)
        ]
    );
    assert_eq!(
        p.user_by_id(u.id).await.unwrap().balance,
        ledger.iter().map(|l| l.delta).sum::<Money>()
    );
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn upgrade_is_prorated_and_rounded_up_to_rubles() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    t.credit(u.id, Money::rubles(1000)).await;
    assert_eq!(
        p.quote_upgrade(u.id, "premium").await,
        Err(PortalError::NoActiveSubscription)
    );
    let bought = p.buy(u.id, "standard", 1).await.unwrap();

    // 20 of 30 days left: (299 − 199) · 20/30 = 66,67 → 67 ₽.
    t.advance(10 * DAY);
    let q = p.quote_upgrade(u.id, "premium").await.unwrap();
    assert_eq!(q.kind, QuoteKind::Upgrade);
    assert_eq!(q.price, Money::rubles(67));
    assert_eq!(q.months, 0);
    assert_eq!(q.expires_at, bought.expires_at, "the term does not change");
    let up = p.upgrade(u.id, "premium").await.unwrap();
    assert_eq!(up.kind, PurchaseKind::Upgrade);
    assert_eq!(up.balance, Money::rubles(1000 - 199 - 67));
    let s = p
        .account_overview(u.id)
        .await
        .unwrap()
        .subscription
        .unwrap();
    assert_eq!((s.plan.as_str(), s.devices_limit), ("premium", 5));
    assert_eq!(s.expires_at, bought.expires_at);
    let l = p.ledger(u.id, 1).await.unwrap().remove(0);
    assert_eq!((l.kind, l.delta), (LedgerKind::Upgrade, Money::rubles(-67)));

    // Not to the same plan, not down.
    assert!(matches!(
        p.upgrade(u.id, "premium").await,
        Err(PortalError::InvalidInput(_))
    ));
    assert_eq!(
        p.quote_upgrade(u.id, "standard").await,
        Err(PortalError::DowngradeWhileActive)
    );

    // buy() of a bigger plan while active is the same upgrade (the term
    // does not change, the chosen months are ignored).
    let v = t.user(2, "Вера").await;
    t.subscribe(v.id, "standard", 1).await;
    t.advance(DAY / 2);
    let q = p.quote_buy(v.id, "premium", 3).await.unwrap();
    assert_eq!(q.kind, QuoteKind::Upgrade);
    // 29,5 days: 100 · 29.5/30 = 98,33 → 99 ₽.
    assert_eq!(q.price, Money::rubles(99));
    assert_eq!(
        p.buy(v.id, "premium", 3).await,
        Err(PortalError::InsufficientFunds {
            missing: Money::rubles(99)
        })
    );
    t.credit(v.id, Money::rubles(99)).await;
    let out = p.buy(v.id, "premium", 3).await.unwrap();
    assert_eq!(out.kind, PurchaseKind::Upgrade);
    assert_eq!(out.balance, Money::ZERO);
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn downgrade_is_refused_while_active_and_device_count_is_checked_after() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    t.subscribe(u.id, "premium", 1).await;
    for _ in 0..4 {
        p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();
    }
    let e = p.quote_buy(u.id, "standard", 1).await.unwrap_err();
    assert_eq!(e, PortalError::DowngradeWhileActive);
    assert!(e.user_message().contains("после окончания"));
    assert_eq!(
        p.buy(u.id, "standard", 1).await,
        Err(PortalError::DowngradeWhileActive)
    );
    assert_eq!(
        p.upgrade(u.id, "standard").await,
        Err(PortalError::DowngradeWhileActive)
    );

    // After expiry the cheaper plan is allowed — but 4 devices > 3.
    t.advance(MONTH + 1);
    t.tick().await;
    t.credit(u.id, Money::rubles(199)).await;
    assert_eq!(
        p.buy(u.id, "standard", 1).await,
        Err(PortalError::TooManyDevices { have: 4, limit: 3 })
    );
    let first = p.list_devices(u.id).await.unwrap().remove(0);
    p.delete_device(u.id, &first.id).await.unwrap();
    let out = p.buy(u.id, "standard", 1).await.unwrap();
    assert!(out.devices_resumed);
    let owner = u.owner_label();
    assert!(t
        .fake()
        .active_devices_of(&owner)
        .iter()
        .all(|d| !d.suspended));
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn auto_renew_at_expiry_then_expiry_without_money() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    assert_eq!(
        p.set_auto_renew(u.id, true).await,
        Err(PortalError::NoActiveSubscription)
    );
    t.credit(u.id, Money::rubles(398)).await;
    let first = p.buy(u.id, "standard", 1).await.unwrap();
    p.set_auto_renew(u.id, true).await.unwrap();
    let dev = p
        .add_device(u.id, "Телефон", Platform::Wireguard)
        .await
        .unwrap();

    t.clock.set(first.expires_at);
    let r = t.tick().await;
    assert_eq!(r.subscriptions.renewed, 1, "{r:?}");
    assert_eq!(r.subscriptions.expired, 0);
    let s = p.subscription(u.id).await.unwrap().unwrap();
    assert_eq!(s.expires_at, first.expires_at + MONTH, "continuous term");
    assert!(s.auto_renew && !s.devices_suspended);
    assert_eq!(p.user_by_id(u.id).await.unwrap().balance, Money::ZERO);
    assert_eq!(
        p.list_purchases(u.id, 1).await.unwrap()[0].kind,
        PurchaseKind::AutoRenew
    );
    assert!(notifications(&t, u.id).contains(&Notification::SubRenewed {
        plan: "Стандарт".into(),
        expires_at: first.expires_at + MONTH,
        auto: true
    }));
    assert!(!t.fake().device(&dev.device.id).unwrap().suspended);

    // Next time there is no money: the subscription ends.
    t.clock.set(s.expires_at);
    let r = t.tick().await;
    assert_eq!((r.subscriptions.renewed, r.subscriptions.expired), (0, 1));
    let d = t.fake().device(&dev.device.id).unwrap();
    assert!(d.suspended);
    assert_eq!(d.suspend_reason.as_deref(), Some(SUSPEND_REASON_EXPIRED));
    assert_eq!(
        notifications(&t, u.id).last(),
        Some(&Notification::SubExpired {})
    );
    // Topping up later does not renew by itself (only at expiry), a
    // purchase does.
    t.credit(u.id, Money::rubles(199)).await;
    assert_eq!(t.tick().await.subscriptions.renewed, 0);
    assert!(p.buy(u.id, "standard", 1).await.unwrap().devices_resumed);
    assert!(!t.fake().device(&dev.device.id).unwrap().suspended);
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn expiry_suspends_after_grace_and_any_purchase_resumes() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    p.admin_update_settings(&owner, &patch(json!({"grace_hours": 2})))
        .await
        .unwrap();
    let u = t.user(1, "Иван").await;
    let bought = t.subscribe(u.id, "standard", 1).await;
    let a = p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();
    let b = p.add_device(u.id, "", Platform::Wireguard).await.unwrap();
    // An administrator's own suspension is kept through all of this.
    p.admin_suspend_device(&owner, &b.device.id).await.unwrap();

    t.clock.set(bought.expires_at + 3600);
    assert_eq!(
        t.tick().await.subscriptions.expired,
        0,
        "within the grace period"
    );
    assert!(!t.fake().device(&a.device.id).unwrap().suspended);
    t.clock.set(bought.expires_at + 2 * 3600);
    assert_eq!(t.tick().await.subscriptions.expired, 1);
    let da = t.fake().device(&a.device.id).unwrap();
    let db = t.fake().device(&b.device.id).unwrap();
    assert!(da.suspended && db.suspended);
    assert_eq!(da.suspend_reason.as_deref(), Some(SUSPEND_REASON_EXPIRED));
    assert_eq!(db.suspend_reason.as_deref(), Some(SUSPEND_REASON_ADMIN));
    let o = p.account_overview(u.id).await.unwrap();
    let s = o.subscription.unwrap();
    assert!(!s.active && s.devices_suspended);
    assert!(o.devices.iter().all(|d| d.suspended));
    assert_eq!(t.tick().await.subscriptions.expired, 0, "only once");
    assert_eq!(
        notifications(&t, u.id)
            .iter()
            .filter(|n| **n == Notification::SubExpired {})
            .count(),
        1
    );
    assert_eq!(
        p.add_device(u.id, "", Platform::Nyqorix).await.unwrap_err(),
        PortalError::NoActiveSubscription
    );

    let out = t.subscribe(u.id, "standard", 1).await;
    assert!(out.devices_resumed);
    assert!(!t.fake().device(&a.device.id).unwrap().suspended);
    assert!(
        t.fake().device(&b.device.id).unwrap().suspended,
        "the administrator's suspension stays"
    );
    let s = p.subscription(u.id).await.unwrap().unwrap();
    assert!(!s.devices_suspended);
    assert!(p
        .account_overview(u.id)
        .await
        .unwrap()
        .devices
        .iter()
        .all(|d| !d.suspended));

    // The control plane is down when the next purchase happens: the
    // purchase stands, the scheduler resumes the devices later.
    t.clock.set(s.expires_at + 2 * 3600);
    t.tick().await;
    assert!(t.fake().device(&a.device.id).unwrap().suspended);
    t.fake().set_unavailable(true);
    let out = t.subscribe(u.id, "standard", 1).await;
    assert!(!out.devices_resumed);
    assert!(
        p.subscription(u.id)
            .await
            .unwrap()
            .unwrap()
            .devices_suspended
    );
    let r = t.tick().await;
    assert!(r.subscriptions.errors >= 1 || !r.errors.is_empty(), "{r:?}");
    t.fake().set_unavailable(false);
    let r = t.tick().await;
    assert_eq!(r.subscriptions.resumed, 1, "{r:?}");
    assert!(!t.fake().device(&a.device.id).unwrap().suspended);
    assert_eq!(
        notifications(&t, u.id).last(),
        Some(&Notification::DevicesResumed {})
    );

    // Down at expiry: retried on the next pass.
    let s = p.subscription(u.id).await.unwrap().unwrap();
    t.clock.set(s.expires_at + 2 * 3600);
    t.fake().set_unavailable(true);
    let r = t.tick().await;
    assert_eq!(r.subscriptions.expired, 0);
    assert!(r.subscriptions.errors >= 1);
    t.fake().set_unavailable(false);
    assert_eq!(t.tick().await.subscriptions.expired, 1);
    assert!(t.fake().device(&a.device.id).unwrap().suspended);
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn reminders_three_days_and_one_day_once_each() {
    let t = TestApp::start().await;
    let p = t.portal();
    let u = t.user(1, "Иван").await;
    let first = t.subscribe(u.id, "standard", 1).await;
    let expiring = |n: &Notification| matches!(n, Notification::SubExpiring { .. });

    t.clock.set(first.expires_at - 4 * DAY);
    assert_eq!(t.tick().await.subscriptions.reminders, 0);
    t.clock.set(first.expires_at - 3 * DAY);
    assert_eq!(t.tick().await.subscriptions.reminders, 1);
    assert_eq!(t.tick().await.subscriptions.reminders, 0, "once");
    assert_eq!(
        notifications(&t, u.id).last(),
        Some(&Notification::SubExpiring {
            days_left: 3,
            expires_at: first.expires_at
        })
    );
    t.clock.set(first.expires_at - DAY + 60);
    assert_eq!(t.tick().await.subscriptions.reminders, 1);
    assert_eq!(t.tick().await.subscriptions.reminders, 0);
    assert_eq!(
        notifications(&t, u.id).last(),
        Some(&Notification::SubExpiring {
            days_left: 1,
            expires_at: first.expires_at
        })
    );
    assert_eq!(
        notifications(&t, u.id)
            .iter()
            .filter(|n| expiring(n))
            .count(),
        2
    );

    // Renewal resets the flags.
    let renewed = t.subscribe(u.id, "standard", 1).await;
    let s = p.subscription(u.id).await.unwrap().unwrap();
    assert!(!s.notified_3d && !s.notified_1d);
    t.clock.set(renewed.expires_at - 2 * DAY);
    assert_eq!(t.tick().await.subscriptions.reminders, 1);
    assert_eq!(
        notifications(&t, u.id)
            .iter()
            .filter(|n| expiring(n))
            .count(),
        3
    );

    // A 3-day trial starts inside the 3-day window: only the 1-day
    // reminder follows.
    let v = t.user(2, "Вера").await;
    let trial = p.start_trial(v.id).await.unwrap();
    assert_eq!(t.tick().await.subscriptions.reminders, 0);
    t.clock.set(trial.expires_at - DAY);
    assert_eq!(t.tick().await.subscriptions.reminders, 1);
    assert_eq!(
        notifications(&t, v.id),
        vec![Notification::SubExpiring {
            days_left: 1,
            expires_at: trial.expires_at
        }]
    );
}

#[tokio::test]
async fn administrator_grants_and_ends_subscriptions() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let u = t.user(1, "Иван").await;
    let stranger = t.user(2, "Чужой").await;
    assert_eq!(
        p.admin_set_subscription(&stranger, u.id, "premium", t.now() + DAY)
            .await,
        Err(PortalError::Forbidden)
    );
    assert!(matches!(
        p.admin_set_subscription(&owner, u.id, "gold", t.now() + DAY)
            .await,
        Err(PortalError::InvalidInput(_))
    ));
    assert!(matches!(
        p.admin_set_subscription(&owner, u.id, "premium", t.now() + 4000 * DAY)
            .await,
        Err(PortalError::InvalidInput(_))
    ));

    let until = t.now() + 10 * DAY;
    p.admin_set_subscription(&owner, u.id, "premium", until)
        .await
        .unwrap();
    let s = p
        .account_overview(u.id)
        .await
        .unwrap()
        .subscription
        .unwrap();
    assert_eq!(
        (s.plan.as_str(), s.expires_at, s.active),
        ("premium", until, true)
    );
    assert_eq!(
        p.list_purchases(u.id, 1).await.unwrap()[0].kind,
        PurchaseKind::AdminGrant
    );
    assert_eq!(
        notifications(&t, u.id),
        vec![Notification::SubRenewed {
            plan: "Премиум".into(),
            expires_at: until,
            auto: false
        }]
    );
    let d = p.add_device(u.id, "", Platform::Nyqorix).await.unwrap();
    let audit = p.list_audit(1).await.unwrap();
    assert_eq!(audit.items[0].action, "subscription.set");
    assert_eq!(audit.items[0].actor, format!("admin:{}", owner.tg_id));

    // An expiry in the past ends it; the scheduler suspends the devices.
    p.admin_set_subscription(&owner, u.id, "premium", t.now() - 1)
        .await
        .unwrap();
    assert_eq!(t.tick().await.subscriptions.expired, 1);
    assert!(t.fake().device(&d.device.id).unwrap().suspended);
    // A new grant resumes them and tells the user.
    p.admin_set_subscription(&owner, u.id, "standard", t.now() + 5 * DAY)
        .await
        .unwrap();
    assert!(!t.fake().device(&d.device.id).unwrap().suspended);
    assert_eq!(
        notifications(&t, u.id).last(),
        Some(&Notification::DevicesResumed {})
    );
    assert_ledger_ok(&t).await;
}

#[tokio::test]
async fn plans_are_edited_and_withdrawn_not_deleted() {
    let t = TestApp::start().await;
    let p = t.portal();
    let owner = t.owner().await;
    let plans = p.list_plans().await.unwrap();
    assert_eq!(
        plans.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["standard", "premium"]
    );
    assert_eq!(plans[1].price(12), Some(Money::rubles(2699)));
    assert_eq!(plans[0].monthly(), Some(Money::rubles(199)));

    let family = PlanEdit {
        id: "family".into(),
        name: "Семейный".into(),
        devices: 10,
        active: true,
        sort: 30,
        prices: vec![(1, Money::rubles(499)), (12, Money::rubles(4990))],
    };
    let user = t.user(1, "Иван").await;
    assert_eq!(
        p.admin_update_plan(&user, family.clone()).await,
        Err(PortalError::Forbidden)
    );
    p.admin_update_plan(&owner, family.clone()).await.unwrap();
    let f = p.plan("family").await.unwrap();
    assert_eq!(
        f.prices,
        vec![(1, Money::rubles(499)), (12, Money::rubles(4990))]
    );
    for bad in [
        PlanEdit {
            prices: vec![(3, Money::rubles(100))],
            ..family.clone()
        },
        PlanEdit {
            prices: vec![(1, Money::ZERO)],
            ..family.clone()
        },
        PlanEdit {
            id: "Bad Id".into(),
            ..family.clone()
        },
        PlanEdit {
            devices: 0,
            ..family.clone()
        },
        PlanEdit {
            name: " ".into(),
            ..family.clone()
        },
    ] {
        assert!(matches!(
            p.admin_update_plan(&owner, bad).await,
            Err(PortalError::InvalidInput(_))
        ));
    }

    // Withdrawn: no new purchases, renewals of current subscribers go on.
    t.subscribe(user.id, "family", 1).await;
    p.admin_update_plan(
        &owner,
        PlanEdit {
            active: false,
            ..family
        },
    )
    .await
    .unwrap();
    assert_eq!(p.active_plans().await.unwrap().len(), 2);
    assert_eq!(p.list_plans().await.unwrap().len(), 3);
    t.subscribe(user.id, "family", 1).await;
    let other = t.user(2, "Вера").await;
    t.credit(other.id, Money::rubles(1000)).await;
    assert!(matches!(
        p.buy(other.id, "family", 1).await,
        Err(PortalError::InvalidInput(_))
    ));
    let audit = p.list_audit(1).await.unwrap();
    assert_eq!(
        audit
            .items
            .iter()
            .filter(|a| a.action == "plan.update" && a.target.as_deref() == Some("family"))
            .count(),
        2
    );
}

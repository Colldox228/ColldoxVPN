//! Texts of the bot: formatting helpers, notifications (outbox) and the
//! short service messages. Everything is `parse_mode = HTML`; every piece
//! of text that comes from users, administrators or settings goes through
//! [`esc`] (the core's escaping helper).

use nyqorix_portal_core::domain::{Notification, Settings, User};
use nyqorix_portal_core::money::Money;
use nyqorix_portal_core::telegram::escape_html;
use nyqorix_portal_core::util::{format_date, truncate_chars};

/// HTML-escapes user-provided text for Telegram (`&`, `<`, `>`, `"`).
pub fn esc(s: &str) -> String {
    escape_html(s)
}

/// Russian plural form: `plural(5, ["устройство", "устройства", "устройств"])`.
pub fn plural(n: i64, forms: [&'static str; 3]) -> &'static str {
    let n = n.unsigned_abs();
    let (d10, d100) = (n % 10, n % 100);
    if d10 == 1 && d100 != 11 {
        forms[0]
    } else if (2..=4).contains(&d10) && !(12..=14).contains(&d100) {
        forms[1]
    } else {
        forms[2]
    }
}

/// «3 устройства».
pub fn devices_word(n: i64) -> String {
    format!(
        "{n} {}",
        plural(n, ["устройство", "устройства", "устройств"])
    )
}

/// «до 3 устройств» (genitive after «до»).
pub fn up_to_devices(n: u32) -> String {
    let word = if n % 10 == 1 && n % 100 != 11 {
        "устройства"
    } else {
        "устройств"
    };
    format!("до {n} {word}")
}

/// «3 месяца».
pub fn months_word(n: u32) -> String {
    format!("{n} {}", plural(n as i64, ["месяц", "месяца", "месяцев"]))
}

/// `DD.MM.YYYY` in the configured time zone.
pub fn date(ts: i64, s: &Settings) -> String {
    format_date(ts, s.timezone_offset_min)
}

/// Telegram link of a contact given as `@name` or `https://…` (button
/// URL); `None` for anything else.
pub fn contact_url(contact: &str) -> Option<String> {
    let c = contact.trim();
    if let Some(name) = c.strip_prefix('@') {
        let ok = (3..=64).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        return ok.then(|| format!("https://t.me/{name}"));
    }
    (c.starts_with("https://") && !c.chars().any(char::is_whitespace)).then(|| c.to_string())
}

/// «Поддержка: @Nyqorix_vpn» line (escaped), empty when no contact is set.
pub fn support_line(s: &Settings) -> String {
    if s.support_contact.trim().is_empty() {
        String::new()
    } else {
        format!("Поддержка: {}", esc(s.support_contact.trim()))
    }
}

/// Reply to a blocked user.
pub fn blocked_text(user: &User, s: &Settings) -> String {
    let mut t = String::from("⛔ <b>Ваш аккаунт заблокирован.</b>");
    if let Some(r) = user
        .blocked_reason
        .as_deref()
        .filter(|r| !r.trim().is_empty())
    {
        t.push_str(&format!("\nПричина: {}", esc(r)));
    }
    let support = s.support_contact.trim();
    if !support.is_empty() {
        t.push_str(&format!(
            "\n\nЕсли это ошибка — напишите в поддержку: {}",
            esc(support)
        ));
    }
    t
}

/// Reply during maintenance (non-admins).
pub fn maintenance_text(s: &Settings) -> String {
    let body = s.maintenance_text.trim();
    let body = if body.is_empty() {
        nyqorix_portal_core::domain::settings::DEFAULT_MAINTENANCE
    } else {
        body
    };
    format!("🛠 {}", esc(body))
}

/// The same for a callback alert (≤ 200 characters, plain text).
pub fn maintenance_alert(s: &Settings) -> String {
    let body = s.maintenance_text.trim();
    let body = if body.is_empty() {
        nyqorix_portal_core::domain::settings::DEFAULT_MAINTENANCE
    } else {
        body
    };
    truncate_chars(&format!("🛠 {body}"), 200)
}

pub const RATE_LIMITED: &str =
    "⏳ Слишком много действий подряд. Подождите минуту и попробуйте снова.";
pub const REGISTRATION_CLOSED: &str =
    "Регистрация новых пользователей временно закрыта. Загляните позже.";
pub const STALE_BUTTON: &str = "Кнопка устарела — открываю меню заново.";
pub const GENERIC_ERROR: &str = "Что-то пошло не так. Попробуйте ещё раз чуть позже.";
pub const RESUME_SOON: &str = "🔓 Доступ на ваших устройствах восстановится в течение нескольких секунд — профили менять не нужно.";

/// Text of an outbox notification (HTML).
pub fn notification_text(n: &Notification, s: &Settings) -> String {
    match n {
        Notification::PaymentPaid { amount, balance } => format!(
            "✅ <b>Баланс пополнен на {amount}</b>\nТекущий баланс: <b>{balance}</b>"
        ),
        Notification::ReferralBonus { amount, from_name } => format!(
            "🎁 Ваш друг {} пополнил баланс — вам начислено <b>{amount}</b>. Спасибо, что рекомендуете нас!",
            esc(from_name)
        ),
        Notification::SubExpiring {
            days_left,
            expires_at,
        } => {
            let when = if *days_left <= 1 {
                "завтра".to_string()
            } else {
                format!(
                    "через {days_left} {}",
                    plural(*days_left, ["день", "дня", "дней"])
                )
            };
            format!(
                "⏰ <b>Подписка заканчивается {when}</b> — {}.\nПродлите заранее, чтобы VPN не отключился. Если включено автопродление и на балансе хватает средств, подписка продлится сама.",
                date(*expires_at, s)
            )
        }
        Notification::SubExpired {} => "⛔ <b>Подписка закончилась</b>, доступ на устройствах приостановлен.\nПродлите подписку — доступ вернётся в течение нескольких секунд, профили менять не нужно.".to_string(),
        Notification::SubRenewed {
            plan,
            expires_at,
            auto,
        } => {
            if *auto {
                format!(
                    "🔁 <b>Подписка «{}» продлена автоматически</b> до {}. Оплата списана с баланса.",
                    esc(plan),
                    date(*expires_at, s)
                )
            } else {
                format!(
                    "✅ <b>Подписка «{}» активна</b> до {}.",
                    esc(plan),
                    date(*expires_at, s)
                )
            }
        }
        Notification::DevicesResumed {} => {
            "🔓 <b>Доступ восстановлен</b> — ваши устройства снова работают.".to_string()
        }
        Notification::AdminMessage { text } => {
            format!("✉️ <b>Сообщение от {}</b>\n\n{}", esc(&s.brand_name), esc(text))
        }
        Notification::Refund { amount } => format!(
            "↩️ <b>Возврат {amount}</b> выполнен: звёзды вернутся на ваш счёт Telegram, сумма списана с баланса."
        ),
    }
}

/// Smallest top-up that covers `missing`: whole rubles, within the
/// configured limits.
pub fn topup_for_missing(missing: Money, s: &Settings) -> Money {
    let want = missing.round_up_to_major();
    want.max(s.topup_min()).min(s.topup_max())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals() {
        let f = ["устройство", "устройства", "устройств"];
        assert_eq!(plural(1, f), "устройство");
        assert_eq!(plural(2, f), "устройства");
        assert_eq!(plural(5, f), "устройств");
        assert_eq!(plural(11, f), "устройств");
        assert_eq!(plural(12, f), "устройств");
        assert_eq!(plural(21, f), "устройство");
        assert_eq!(plural(22, f), "устройства");
        assert_eq!(plural(0, f), "устройств");
        assert_eq!(devices_word(3), "3 устройства");
        assert_eq!(up_to_devices(3), "до 3 устройств");
        assert_eq!(up_to_devices(1), "до 1 устройства");
        assert_eq!(up_to_devices(21), "до 21 устройства");
        assert_eq!(months_word(1), "1 месяц");
        assert_eq!(months_word(3), "3 месяца");
        assert_eq!(months_word(12), "12 месяцев");
    }

    #[test]
    fn contacts() {
        assert_eq!(
            contact_url("@Nyqorix_vpn").as_deref(),
            Some("https://t.me/Nyqorix_vpn")
        );
        assert_eq!(
            contact_url("https://t.me/x_y").as_deref(),
            Some("https://t.me/x_y")
        );
        assert_eq!(contact_url("@a b"), None);
        assert_eq!(contact_url("javascript:alert(1)"), None);
        assert_eq!(contact_url(""), None);
    }

    #[test]
    fn notifications_escape_and_format() {
        let s = Settings::default();
        let t = notification_text(
            &Notification::ReferralBonus {
                amount: Money::rubles(30),
                from_name: "<b>Eve</b> & co".into(),
            },
            &s,
        );
        assert!(t.contains("&lt;b&gt;Eve&lt;/b&gt; &amp; co"), "{t}");
        assert!(t.contains("30\u{a0}₽"));
        let t = notification_text(
            &Notification::AdminMessage {
                text: "<script>".into(),
            },
            &s,
        );
        assert!(t.contains("&lt;script&gt;") && !t.contains("<script>"));
        // 2026-11-12 00:00 UTC → 12.11.2026 in Moscow.
        let t = notification_text(
            &Notification::SubExpiring {
                days_left: 3,
                expires_at: 1_794_441_600,
            },
            &s,
        );
        assert!(t.contains("через 3 дня") && t.contains("12.11.2026"), "{t}");
        let t = notification_text(
            &Notification::SubExpiring {
                days_left: 1,
                expires_at: 1_794_441_600,
            },
            &s,
        );
        assert!(t.contains("завтра"), "{t}");
        let t = notification_text(
            &Notification::PaymentPaid {
                amount: Money::rubles(1000),
                balance: Money::rubles(1050),
            },
            &s,
        );
        assert!(t.contains("1\u{a0}000\u{a0}₽") && t.contains("1\u{a0}050\u{a0}₽"));
        for n in [
            Notification::SubExpired {},
            Notification::DevicesResumed {},
            Notification::Refund {
                amount: Money::rubles(5),
            },
            Notification::SubRenewed {
                plan: "Стандарт".into(),
                expires_at: 1_794_441_600,
                auto: true,
            },
            Notification::SubRenewed {
                plan: "Стандарт".into(),
                expires_at: 1_794_441_600,
                auto: false,
            },
        ] {
            assert!(!notification_text(&n, &s).is_empty());
        }
    }

    #[test]
    fn blocked_and_maintenance_texts() {
        let s = Settings::default();
        let u = User {
            id: 1,
            tg_id: 2,
            username: None,
            first_name: None,
            last_name: None,
            created_at: 0,
            last_seen_at: 0,
            referrer_id: None,
            ref_code: "abcd1234".into(),
            balance: Money::ZERO,
            blocked: true,
            blocked_reason: Some("<спам>".into()),
            is_admin: false,
            bot_blocked: false,
            trial_used: false,
            welcome_bonus_paid: false,
        };
        let t = blocked_text(&u, &s);
        assert!(t.contains("&lt;спам&gt;") && t.contains("@Nyqorix_vpn"));
        let mut s2 = s.clone();
        s2.maintenance_text = "Работы <до 18:00>".into();
        assert_eq!(maintenance_text(&s2), "🛠 Работы &lt;до 18:00&gt;");
        s2.maintenance_text = "x".repeat(500);
        assert_eq!(maintenance_alert(&s2).chars().count(), 200);
    }

    #[test]
    fn topup_for_missing_respects_limits() {
        let s = Settings::default();
        assert_eq!(
            topup_for_missing(Money::from_minor(34_901), &s),
            Money::rubles(350)
        );
        assert_eq!(topup_for_missing(Money::rubles(10), &s), Money::rubles(50));
        assert_eq!(
            topup_for_missing(Money::rubles(90_000), &s),
            Money::rubles(50_000)
        );
    }
}

//! Screens of the single-message menu (design §8): pure functions from
//! domain views to text + inline keyboard. No I/O here, so every screen is
//! unit-tested directly.

use nyqorix_portal_core::domain::{
    AccountOverview, DeviceView, PlanView, Platform, PurchaseKind, PurchaseOutcome, Quote,
    QuoteKind, ReferralStats, Settings, SubscriptionView,
};
use nyqorix_portal_core::money::Money;
use nyqorix_portal_core::payments::stars;
use nyqorix_portal_core::telegram::{InlineKeyboardButton, InlineKeyboardMarkup};
use nyqorix_portal_core::util::percent_encode;

use crate::callback::{Callback, Section, TopupMethod};
use crate::texts::{
    contact_url, date, esc, months_word, plural, support_line, topup_for_missing, up_to_devices,
    RESUME_SOON,
};

/// Text and keyboard of one menu state.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub text: String,
    pub keyboard: InlineKeyboardMarkup,
}

impl Screen {
    pub fn new(text: impl Into<String>, rows: Vec<Vec<InlineKeyboardButton>>) -> Self {
        Self {
            text: text.into(),
            keyboard: InlineKeyboardMarkup::new(rows),
        }
    }

    /// Prepends a status line (e.g. «✅ Имя изменено.»).
    pub fn with_notice(mut self, notice: &str) -> Self {
        self.text = format!("{notice}\n\n{}", self.text);
        self
    }
}

pub fn btn(text: impl Into<String>, cb: Callback) -> InlineKeyboardButton {
    InlineKeyboardButton::callback(text, cb.data())
}

pub fn url_btn(text: impl Into<String>, url: impl Into<String>) -> InlineKeyboardButton {
    InlineKeyboardButton::url(text, url)
}

fn back(to: Callback) -> InlineKeyboardButton {
    btn("« Назад", to)
}

fn to_menu() -> InlineKeyboardButton {
    btn("« В меню", Callback::Menu(Section::Main))
}

/// Buttons two per row.
fn pairs(buttons: Vec<InlineKeyboardButton>) -> Vec<Vec<InlineKeyboardButton>> {
    buttons.chunks(2).map(|c| c.to_vec()).collect()
}

/// `Тариф · до DD.MM.YYYY (ещё N дн.)` and friends.
fn subscription_line(sub: Option<&SubscriptionView>, s: &Settings) -> String {
    match sub {
        None => "нет активной подписки".to_string(),
        Some(v) if v.active => format!(
            "<b>{}</b>{} · до {} (ещё {} дн.)",
            esc(&v.plan_name),
            if v.is_trial {
                " (пробный период)"
            } else {
                ""
            },
            date(v.expires_at, s),
            v.days_left
        ),
        Some(v) => format!(
            "<b>{}</b> · истекла {}",
            esc(&v.plan_name),
            date(v.expires_at, s)
        ),
    }
}

fn active_sub(o: &AccountOverview) -> Option<&SubscriptionView> {
    o.subscription.as_ref().filter(|s| s.active)
}

// ---- main menu ------------------------------------------------------------

/// The main menu. `cabinet_url` — one-time login link (none without a
/// public site); `welcome` — first contact (the welcome text goes first).
pub fn main_menu(
    o: &AccountOverview,
    s: &Settings,
    cabinet_url: Option<&str>,
    welcome: bool,
) -> Screen {
    let mut t = String::new();
    if welcome && !s.welcome_text.trim().is_empty() {
        t.push_str(&esc(s.welcome_text.trim()));
        t.push_str("\n\n");
    }
    t.push_str(&format!("🛡 <b>{}</b>\n\n", esc(&s.brand_name)));
    t.push_str(&format!(
        "Подписка: {}\n",
        subscription_line(o.subscription.as_ref(), s)
    ));
    let devices = match active_sub(o) {
        Some(v) => format!("{} из {}", o.devices.len(), v.devices_limit),
        None => o.devices.len().to_string(),
    };
    t.push_str(&format!(
        "Баланс: <b>{}</b> · Устройства: {devices}",
        o.balance
    ));
    if o.trial_available {
        t.push_str(&format!(
            "\n\n🎁 Пробный период на {} дн. — бесплатно, в разделе «Подписка».",
            s.trial_days
        ));
    } else if o
        .subscription
        .as_ref()
        .is_some_and(|v| !v.active && !o.devices.is_empty())
    {
        t.push_str("\n\n⚠️ Устройства приостановлены — продлите подписку.");
    }
    let mut rows = vec![
        vec![
            btn("💳 Пополнить", Callback::Menu(Section::Topup)),
            btn("⭐ Подписка", Callback::Menu(Section::Sub)),
        ],
        vec![
            btn("📱 Устройства", Callback::Menu(Section::Devices)),
            btn("🎁 Пригласить", Callback::Menu(Section::Referral)),
        ],
    ];
    let mut row = vec![btn("⬇️ Приложение", Callback::Menu(Section::App))];
    if let Some(url) = cabinet_url {
        row.push(url_btn("🌐 Личный кабинет", url));
    }
    rows.push(row);
    rows.push(vec![btn("❓ Помощь", Callback::Menu(Section::Help))]);
    Screen::new(t, rows)
}

// ---- top-up ----------------------------------------------------------------

pub fn topup(balance: Money, s: &Settings) -> Screen {
    let t = format!(
        "💳 <b>Пополнение баланса</b>\n\nБаланс: <b>{balance}</b>\nВыберите сумму или введите свою — от {} до {}.",
        s.topup_min(),
        s.topup_max()
    );
    let amounts = s
        .topup_amounts()
        .into_iter()
        .map(|a| btn(a.to_string(), Callback::TopupAmount(a)))
        .collect();
    let mut rows = pairs(amounts);
    rows.push(vec![btn("✏️ Другая сумма", Callback::TopupCustom)]);
    rows.push(vec![back(Callback::Menu(Section::Main))]);
    Screen::new(t, rows)
}

/// Which payment methods are available right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Methods {
    pub stars: bool,
    pub cryptobot: bool,
    pub crypto_assets: Vec<String>,
}

pub fn topup_methods(amount: Money, m: &Methods, s: &Settings) -> Screen {
    let n_stars = stars::stars_for(amount, s.stars_rate_minor.max(1));
    let mut t = format!("💳 <b>Пополнение на {amount}</b>\n\n");
    let mut rows = vec![];
    if !m.stars && !m.cryptobot {
        t.push_str("Пополнение сейчас недоступно. Попробуйте позже");
        let support = s.support_contact.trim();
        if !support.is_empty() {
            t.push_str(&format!(" или напишите в поддержку: {}", esc(support)));
        }
        t.push('.');
    } else {
        t.push_str("Выберите способ оплаты:\n");
        if m.stars {
            t.push_str(&format!(
                "⭐ <b>Telegram Stars</b> — {n_stars} ⭐ (1 ⭐ = {})\n",
                Money::from_minor(s.stars_rate_minor)
            ));
            rows.push(vec![btn(
                format!("⭐ Оплатить звёздами — {n_stars} ⭐"),
                Callback::TopupPay(amount, TopupMethod::Stars),
            )]);
        }
        if m.cryptobot {
            let assets = if m.crypto_assets.is_empty() {
                "криптовалюта".to_string()
            } else {
                esc(&m.crypto_assets.join(", "))
            };
            t.push_str(&format!(
                "💎 <b>CryptoBot</b> — {assets} по курсу CryptoBot\n"
            ));
            rows.push(vec![btn(
                "💎 Криптовалюта (CryptoBot)",
                Callback::TopupPay(amount, TopupMethod::CryptoBot),
            )]);
        }
        t.push_str("\nБаланс пополнится сразу после оплаты.");
    }
    rows.push(vec![back(Callback::Menu(Section::Topup))]);
    Screen::new(t, rows)
}

pub fn topup_custom_prompt(s: &Settings) -> Screen {
    Screen::new(
        format!(
            "✏️ Введите сумму пополнения в рублях — от {} до {}.\nНапример: <code>750</code>",
            s.topup_min(),
            s.topup_max()
        ),
        vec![vec![btn("« Отмена", Callback::Menu(Section::Topup))]],
    )
}

pub fn topup_custom_invalid(reason: &str, s: &Settings) -> Screen {
    Screen::new(
        format!(
            "⚠️ {}\n\nПополнить можно на сумму от {} до {}. Введите число, например <code>750</code>.",
            esc(reason),
            s.topup_min(),
            s.topup_max()
        ),
        vec![vec![btn("« Отмена", Callback::Menu(Section::Topup))]],
    )
}

pub fn stars_invoice_sent(amount: Money, n_stars: i64) -> Screen {
    Screen::new(
        format!(
            "⭐ <b>Счёт на {amount} отправлен</b>\n\nНажмите «Оплатить» в сообщении ниже — {n_stars} ⭐. Баланс пополнится сразу после оплаты, мы пришлём уведомление."
        ),
        vec![vec![back(Callback::Menu(Section::Topup))]],
    )
}

pub fn cryptobot_invoice(amount: Money, pay_url: Option<&str>) -> Screen {
    let mut rows = vec![];
    if let Some(u) = pay_url {
        rows.push(vec![url_btn("💎 Оплатить в CryptoBot", u)]);
    }
    rows.push(vec![back(Callback::Menu(Section::Topup))]);
    Screen::new(
        format!(
            "💎 <b>Счёт CryptoBot на {amount}</b>\n\nОплатите его в течение часа. Баланс пополнится автоматически — мы пришлём уведомление."
        ),
        rows,
    )
}

// ---- subscription ----------------------------------------------------------

fn plan_short(p: &PlanView) -> String {
    match p.monthly() {
        Some(m) => format!("{} · {} устр. · {m}/мес.", p.name, p.devices),
        None => format!("{} · {} устр.", p.name, p.devices),
    }
}

/// «Подписка» section. `plans` — plans on sale.
pub fn subscription(o: &AccountOverview, plans: &[PlanView], s: &Settings) -> Screen {
    let mut t = String::from("⭐ <b>Подписка</b>\n\n");
    let mut rows = vec![];
    match o.subscription.as_ref() {
        Some(v) if v.active => {
            t.push_str(&format!(
                "Тариф: <b>{}</b>{} — {}\n",
                esc(&v.plan_name),
                if v.is_trial {
                    " (пробный период)"
                } else {
                    ""
                },
                up_to_devices(v.devices_limit)
            ));
            t.push_str(&format!(
                "Действует до <b>{}</b> (ещё {} дн.)\n",
                date(v.expires_at, s),
                v.days_left
            ));
            t.push_str(&format!(
                "Автопродление: {}\n",
                if v.auto_renew {
                    "включено ✅"
                } else {
                    "выключено"
                }
            ));
            t.push_str(&format!("Баланс: <b>{}</b>", o.balance));
            if v.is_trial {
                t.push_str("\n\nОформите подписку заранее — оплаченный срок начнётся после пробного периода.");
            } else {
                t.push_str("\n\nАвтопродление продлевает подписку на месяц в день окончания, если на балансе хватает средств.");
            }
            let renew_label = if v.is_trial {
                format!("💳 Оформить «{}»", v.plan_name)
            } else {
                format!("🔄 Продлить «{}»", v.plan_name)
            };
            rows.push(vec![btn(renew_label, Callback::SubBuy(v.plan.clone()))]);
            for p in plans.iter().filter(|p| p.devices > v.devices_limit) {
                rows.push(vec![btn(
                    format!("⬆️ Перейти на «{}» ({} устр.)", p.name, p.devices),
                    Callback::SubUpgradeQuote(p.id.clone()),
                )]);
            }
            rows.push(vec![if v.auto_renew {
                btn("🔁 Выключить автопродление", Callback::SubAuto(false))
            } else {
                btn("🔁 Включить автопродление", Callback::SubAuto(true))
            }]);
        }
        other => {
            match other {
                Some(v) => {
                    t.push_str(&format!(
                        "Подписка «{}» истекла {}.\n",
                        esc(&v.plan_name),
                        date(v.expires_at, s)
                    ));
                    if !o.devices.is_empty() {
                        t.push_str("⚠️ Устройства приостановлены. После оплаты доступ вернётся в течение нескольких секунд — профили менять не нужно.\n");
                    }
                }
                None => t.push_str("Сейчас подписки нет.\n"),
            }
            t.push_str(&format!("Баланс: <b>{}</b>\n\n<b>Тарифы</b>\n", o.balance));
            for p in plans {
                let price = p
                    .monthly()
                    .map(|m| format!(", от {m} в месяц"))
                    .unwrap_or_default();
                t.push_str(&format!(
                    "• <b>{}</b> — {}{price}\n",
                    esc(&p.name),
                    up_to_devices(p.devices)
                ));
            }
            if plans.is_empty() {
                t.push_str("Сейчас тарифы недоступны.\n");
            }
            if o.trial_available {
                t.push_str(&format!(
                    "\n🎁 Можно начать с бесплатного пробного периода на {} дн.",
                    s.trial_days
                ));
                rows.push(vec![btn(
                    format!("🎁 Попробовать бесплатно — {} дн.", s.trial_days),
                    Callback::Trial,
                )]);
            }
            let current = other.map(|v| v.plan.as_str());
            for p in plans {
                let label = if Some(p.id.as_str()) == current {
                    format!("🔄 Продлить «{}»", p.name)
                } else {
                    plan_short(p)
                };
                rows.push(vec![btn(label, Callback::SubBuy(p.id.clone()))]);
            }
        }
    }
    rows.push(vec![back(Callback::Menu(Section::Main))]);
    Screen::new(t.trim_end().to_string(), rows)
}

/// Term choice for a plan (`sub:buy:<plan>`).
pub fn plan_terms(p: &PlanView, o: &AccountOverview, s: &Settings) -> Screen {
    let mut t = format!(
        "⭐ <b>{}</b> — {}\n\n",
        esc(&p.name),
        up_to_devices(p.devices)
    );
    match active_sub(o) {
        Some(v) if v.plan == p.id => t.push_str(&format!(
            "Срок добавится к текущей подписке (сейчас до {}).\n",
            date(v.expires_at, s)
        )),
        _ => t.push_str("Подписка начнётся сразу после оплаты.\n"),
    }
    t.push_str(&format!("Баланс: <b>{}</b>\n\nВыберите срок:", o.balance));
    let mut rows = vec![];
    for (months, price) in &p.prices {
        let mut label = format!("{} — {price}", months_word(*months));
        if *months > 1 {
            let per = Money::from_minor(price.minor() / *months as i64).round_up_to_major();
            label.push_str(&format!(" · {per}/мес."));
        }
        rows.push(vec![btn(label, Callback::SubQuote(p.id.clone(), *months))]);
    }
    rows.push(vec![back(Callback::Menu(Section::Sub))]);
    Screen::new(t, rows)
}

/// Confirmation of a purchase, renewal or upgrade: the kind and the exact
/// price come before the button. `current_plan` — name of the plan the
/// user has now (upgrades).
pub fn quote(q: &Quote, current_plan: Option<&str>, s: &Settings) -> Screen {
    let mut t = String::new();
    let (confirm, back_to) = match q.kind {
        QuoteKind::New => {
            t.push_str("🧾 <b>Новая подписка</b>\n\n");
            t.push_str(&format!(
                "Тариф: <b>{}</b> на {}\nНачало: сразу после оплаты\nДействует до: <b>{}</b>\n",
                esc(&q.plan_name),
                months_word(q.months),
                date(q.expires_at, s)
            ));
            (
                Callback::SubConfirm(q.plan.clone(), q.months),
                Callback::SubBuy(q.plan.clone()),
            )
        }
        QuoteKind::Renew => {
            t.push_str("🧾 <b>Продление подписки</b>\n\n");
            t.push_str(&format!(
                "Тариф: <b>{}</b> на {}\nДействует до: {} → <b>{}</b>\n",
                esc(&q.plan_name),
                months_word(q.months),
                date(q.starts_at, s),
                date(q.expires_at, s)
            ));
            (
                Callback::SubConfirm(q.plan.clone(), q.months),
                Callback::SubBuy(q.plan.clone()),
            )
        }
        QuoteKind::Upgrade => {
            t.push_str("🧾 <b>Повышение тарифа</b>\n\n");
            match current_plan {
                Some(cur) => t.push_str(&format!(
                    "Тариф: {} → <b>{}</b>\n",
                    esc(cur),
                    esc(&q.plan_name)
                )),
                None => t.push_str(&format!("Новый тариф: <b>{}</b>\n", esc(&q.plan_name))),
            }
            t.push_str(&format!(
                "Срок не меняется: до <b>{}</b>\nОплачивается разница за оставшиеся дни.\n",
                date(q.expires_at, s)
            ));
            (
                Callback::SubUpgrade(q.plan.clone()),
                Callback::Menu(Section::Sub),
            )
        }
    };
    t.push_str(&format!("К оплате: <b>{}</b>\n", q.price));
    let mut rows = vec![];
    if q.affordable() {
        t.push_str(&format!(
            "Баланс: {} → <b>{}</b>",
            q.balance, q.balance_after
        ));
        let label = if q.kind == QuoteKind::Upgrade {
            format!("✅ Доплатить {}", q.price)
        } else {
            format!("✅ Оплатить {}", q.price)
        };
        rows.push(vec![btn(label, confirm)]);
    } else {
        let missing = q.missing();
        t.push_str(&format!(
            "Баланс: <b>{}</b>\n\n⚠️ Не хватает <b>{missing}</b>. Пополните баланс и вернитесь к оплате.",
            q.balance
        ));
        let amount = topup_for_missing(missing, s);
        rows.push(vec![btn(
            format!("💳 Пополнить на {amount}"),
            Callback::TopupAmount(amount),
        )]);
        rows.push(vec![btn("💳 Другая сумма", Callback::Menu(Section::Topup))]);
    }
    rows.push(vec![back(back_to)]);
    Screen::new(t, rows)
}

/// After a purchase, renewal, upgrade or trial.
pub fn purchase_done(out: &PurchaseOutcome, has_devices: bool, s: &Settings) -> Screen {
    let until = date(out.expires_at, s);
    let mut t = match out.kind {
        PurchaseKind::Trial => format!(
            "🎁 <b>Пробный период активирован!</b>\n\nТариф «{}» до <b>{until}</b>.\nТеперь добавьте устройство и подключайтесь.",
            esc(&out.plan_name)
        ),
        PurchaseKind::Upgrade => format!(
            "✅ <b>Тариф повышен до «{}»</b>\n\nПодписка действует до <b>{until}</b>.\nСписано: {} · Баланс: <b>{}</b>",
            esc(&out.plan_name),
            out.price,
            out.balance
        ),
        PurchaseKind::Renew | PurchaseKind::AutoRenew => format!(
            "✅ <b>Подписка «{}» продлена</b> до <b>{until}</b>.\n\nСписано: {} · Баланс: <b>{}</b>",
            esc(&out.plan_name),
            out.price,
            out.balance
        ),
        PurchaseKind::New | PurchaseKind::AdminGrant => format!(
            "✅ <b>Подписка «{}» оформлена</b> до <b>{until}</b>.\n\nСписано: {} · Баланс: <b>{}</b>",
            esc(&out.plan_name),
            out.price,
            out.balance
        ),
    };
    if out.devices_resumed {
        t.push_str("\n\n");
        t.push_str(RESUME_SOON);
    }
    let first = if has_devices {
        btn("📱 Устройства", Callback::Menu(Section::Devices))
    } else {
        btn("➕ Добавить устройство", Callback::DeviceAdd)
    };
    Screen::new(t, vec![vec![first], vec![to_menu()]])
}

// ---- devices ---------------------------------------------------------------

fn platform_short(p: Platform) -> &'static str {
    match p {
        Platform::Nyqorix => "Nyqorix VPN",
        Platform::Wireguard => "WireGuard",
    }
}

fn platform_icon(p: Platform) -> &'static str {
    match p {
        Platform::Nyqorix => "🤖",
        Platform::Wireguard => "🛡",
    }
}

pub fn devices(o: &AccountOverview) -> Screen {
    let sub = active_sub(o);
    let mut t = match sub {
        Some(v) => format!(
            "📱 <b>Устройства</b> — {} из {}\n\n",
            o.devices.len(),
            v.devices_limit
        ),
        None => "📱 <b>Устройства</b>\n\n".to_string(),
    };
    if o.devices.is_empty() {
        t.push_str("Устройств пока нет. Добавьте первое — профиль придёт сюда QR-кодом и файлом.");
    } else {
        for (i, d) in o.devices.iter().enumerate() {
            t.push_str(&format!(
                "{}. <b>{}</b> — {}{}\n",
                i + 1,
                esc(&d.name),
                platform_short(d.platform),
                if d.suspended { " ⏸" } else { "" }
            ));
        }
        t.push_str(
            "\nНажмите на устройство, чтобы перевыпустить профиль, переименовать или удалить его.",
        );
    }
    if sub.is_none() {
        t.push_str("\n\n⚠️ Нет активной подписки: добавить устройство нельзя");
        if o.devices.is_empty() {
            t.push('.');
        } else {
            t.push_str(", а доступ на существующих приостановлен.");
        }
    }
    let mut rows: Vec<Vec<InlineKeyboardButton>> = o
        .devices
        .iter()
        .map(|d| {
            vec![btn(
                format!("{} {}", platform_icon(d.platform), d.name),
                Callback::Device(d.id.clone()),
            )]
        })
        .collect();
    if sub.is_some() {
        rows.push(vec![btn("➕ Добавить устройство", Callback::DeviceAdd)]);
    } else {
        rows.push(vec![btn(
            "⭐ Оформить подписку",
            Callback::Menu(Section::Sub),
        )]);
    }
    rows.push(vec![back(Callback::Menu(Section::Main))]);
    Screen::new(t, rows)
}

pub fn device(d: &DeviceView, s: &Settings) -> Screen {
    let status = if d.suspended {
        "⏸ приостановлено — подписка не активна"
    } else {
        "✅ работает"
    };
    let t = format!(
        "{} <b>{}</b>\n\nПриложение: {}\nДобавлено: {}\nПоследний профиль: {}\nСтатус: {status}",
        platform_icon(d.platform),
        esc(&d.name),
        d.platform.label(),
        date(d.created_at, s),
        date(d.last_profile_at, s)
    );
    Screen::new(
        t,
        vec![
            vec![btn(
                "🔑 Перевыпустить профиль",
                Callback::DeviceReissue(d.id.clone()),
            )],
            vec![
                btn("✏️ Переименовать", Callback::DeviceRename(d.id.clone())),
                btn("🗑 Удалить", Callback::DeviceDelete(d.id.clone())),
            ],
            vec![btn("« Устройства", Callback::Menu(Section::Devices))],
        ],
    )
}

pub fn device_platforms() -> Screen {
    Screen::new(
        "➕ <b>Новое устройство</b>\n\nВыберите приложение:\n\
         🤖 <b>Nyqorix VPN</b> — наше приложение для Android с протоколом NQX: работает даже там, где обычный VPN блокируют.\n\
         🛡 <b>WireGuard</b> — официальное приложение для iPhone, iPad, Windows, macOS, Linux и Android.",
        vec![
            vec![btn(
                "🤖 Nyqorix VPN (Android)",
                Callback::DeviceAddPlatform(Platform::Nyqorix),
            )],
            vec![btn(
                "🛡 WireGuard (iPhone, ПК, Android)",
                Callback::DeviceAddPlatform(Platform::Wireguard),
            )],
            vec![back(Callback::Menu(Section::Devices))],
        ],
    )
}

/// After a profile was issued (add or reissue); the profile itself follows
/// in separate messages.
pub fn device_issued(d: &DeviceView, reissued: bool, s: &Settings) -> Screen {
    let ttl = s.profile_message_ttl_min;
    let head = if reissued {
        format!("✅ <b>Новый профиль для «{}» готов</b>", esc(&d.name))
    } else {
        format!("✅ <b>Устройство «{}» добавлено</b>", esc(&d.name))
    };
    let how = match d.platform {
        Platform::Nyqorix => "QR-код, файл профиля и ссылка",
        Platform::Wireguard => "QR-код и файл конфигурации WireGuard",
    };
    let mut t = format!(
        "{head}\n\nПрофиль отправлен ниже: {how}.\n⏳ Сообщения с ключами удалятся через {ttl} {} — добавьте профиль в приложение сейчас. Потеряли — нажмите «Перевыпустить профиль».",
        plural(ttl as i64, ["минуту", "минуты", "минут"])
    );
    if reissued {
        t.push_str("\n\nСтарый профиль больше не работает.");
    }
    Screen::new(
        t,
        vec![
            vec![btn(
                "✏️ Переименовать",
                Callback::DeviceRename(d.id.clone()),
            )],
            vec![
                btn("📱 Устройства", Callback::Menu(Section::Devices)),
                to_menu(),
            ],
        ],
    )
}

pub fn reissue_confirm(d: &DeviceView) -> Screen {
    Screen::new(
        format!(
            "🔑 <b>Перевыпустить профиль «{}»?</b>\n\nБудут созданы новые ключи. Старый профиль сразу перестанет работать — новый нужно будет добавить в приложение.",
            esc(&d.name)
        ),
        vec![
            vec![btn(
                "✅ Да, перевыпустить",
                Callback::DeviceReissueConfirm(d.id.clone()),
            )],
            vec![btn("« Отмена", Callback::Device(d.id.clone()))],
        ],
    )
}

pub fn delete_confirm(d: &DeviceView) -> Screen {
    Screen::new(
        format!(
            "🗑 <b>Удалить устройство «{}»?</b>\n\nПрофиль перестанет работать сразу. Это действие нельзя отменить.",
            esc(&d.name)
        ),
        vec![
            vec![btn(
                "🗑 Да, удалить",
                Callback::DeviceDeleteConfirm(d.id.clone()),
            )],
            vec![btn("« Отмена", Callback::Device(d.id.clone()))],
        ],
    )
}

pub fn rename_prompt(d: &DeviceView) -> Screen {
    Screen::new(
        format!(
            "✏️ Введите новое имя для «{}» — до 32 символов, например <code>Телефон</code>.",
            esc(&d.name)
        ),
        vec![vec![btn("« Отмена", Callback::Device(d.id.clone()))]],
    )
}

pub fn rename_invalid(reason: &str, device_id: &str) -> Screen {
    Screen::new(
        format!("⚠️ {}\n\nВведите другое имя — до 32 символов.", esc(reason)),
        vec![vec![btn(
            "« Отмена",
            Callback::Device(device_id.to_string()),
        )]],
    )
}

// ---- referral, app, help, cabinet ----------------------------------------------

pub fn referral(stats: &ReferralStats, bot_link: &str, site_link: &str, s: &Settings) -> Screen {
    let mut t = format!(
        "🎁 <b>Приглашайте друзей</b>\n\nВаша ссылка (нажмите, чтобы скопировать):\n<code>{}</code>\n",
        esc(bot_link)
    );
    if !site_link.is_empty() {
        t.push_str(&format!("Для сайта: <code>{}</code>\n", esc(site_link)));
    }
    t.push('\n');
    if s.referral_percent > 0 {
        t.push_str(&format!(
            "• Вы получаете <b>{} %</b> от каждого пополнения друга.\n",
            s.referral_percent
        ));
    }
    if s.welcome_bonus().is_positive() {
        t.push_str(&format!(
            "• Друг получает <b>{}</b> при первом пополнении.\n",
            s.welcome_bonus()
        ));
    }
    t.push_str(&format!(
        "\nПриглашено: <b>{}</b> · Оплатили: <b>{}</b> · Заработано: <b>{}</b>",
        stats.invited, stats.paid, stats.earned
    ));
    let share_text = format!("{} — быстрый VPN. Подключайся:", s.brand_name);
    let share = format!(
        "https://t.me/share/url?url={}&text={}",
        percent_encode(bot_link),
        percent_encode(&share_text)
    );
    Screen::new(
        t,
        vec![
            vec![url_btn("📤 Поделиться ссылкой", share)],
            vec![back(Callback::Menu(Section::Main))],
        ],
    )
}

/// How the bot can hand out the APK.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApkSource {
    /// A file in `data_dir/downloads`: sent as a document (`app:apk`).
    File,
    /// A link (external URL or the site's `/download` page).
    Link(String),
    None,
}

pub const WIREGUARD_IOS: &str = "https://apps.apple.com/app/wireguard/id1441195209";
pub const WIREGUARD_ANDROID: &str =
    "https://play.google.com/store/apps/details?id=com.wireguard.android";
pub const WIREGUARD_DESKTOP: &str = "https://www.wireguard.com/install/";

pub fn app(s: &Settings, apk: &ApkSource, download_page: Option<&str>) -> Screen {
    let mut t = String::from("⬇️ <b>Приложения</b>\n\n<b>Nyqorix VPN для Android</b>");
    if !s.app_version.trim().is_empty() {
        t.push_str(&format!(" — версия {}", esc(s.app_version.trim())));
    }
    t.push_str("\nНаше приложение с протоколом NQX: работает даже там, где обычный VPN блокируют.");
    if !s.app_changelog.trim().is_empty() {
        let log = nyqorix_portal_core::util::truncate_chars(s.app_changelog.trim(), 600);
        t.push_str(&format!("\n\nЧто нового:\n{}", esc(&log)));
    }
    if *apk == ApkSource::None {
        t.push_str("\n\nФайл приложения скоро появится здесь.");
    }
    t.push_str(
        "\n\n<b>iPhone, iPad, Windows, macOS, Linux</b> — официальное приложение WireGuard. \
         Профиль для него выдаётся в разделе «Устройства».",
    );
    let mut rows = vec![];
    match apk {
        ApkSource::File => rows.push(vec![btn("📥 Скачать APK", Callback::AppApk)]),
        ApkSource::Link(u) => rows.push(vec![url_btn("📥 Скачать APK", u.clone())]),
        ApkSource::None => {}
    }
    if let Some(page) = download_page {
        rows.push(vec![url_btn("🌐 Страница загрузки", page)]);
    }
    rows.push(vec![
        url_btn("WireGuard: iPhone, iPad", WIREGUARD_IOS),
        url_btn("WireGuard: Android", WIREGUARD_ANDROID),
    ]);
    rows.push(vec![url_btn(
        "WireGuard: Windows, macOS, Linux",
        WIREGUARD_DESKTOP,
    )]);
    rows.push(vec![back(Callback::Menu(Section::Main))]);
    Screen::new(t, rows)
}

pub fn help(s: &Settings) -> Screen {
    let mut t = format!("❓ <b>Помощь</b>\n\n{}", esc(s.help_text.trim()));
    let support = support_line(s);
    if !support.is_empty() {
        t.push_str(&format!("\n\n{support}"));
    }
    t.push_str("\nУсловия использования — /terms, вопросы по оплате — /paysupport.");
    let mut rows = vec![];
    if let Some(u) = contact_url(&s.support_contact) {
        rows.push(vec![url_btn("💬 Написать в поддержку", u)]);
    }
    rows.push(vec![back(Callback::Menu(Section::Main))]);
    Screen::new(t, rows)
}

/// `/terms`, `/paysupport`: a settings text with the support contact.
pub fn info_text(title: &str, body: &str, s: &Settings) -> Screen {
    let mut t = format!("<b>{}</b>\n\n{}", esc(title), esc(body.trim()));
    let support = support_line(s);
    if !support.is_empty() {
        t.push_str(&format!("\n\n{support}"));
    }
    let mut rows = vec![];
    if let Some(u) = contact_url(&s.support_contact) {
        rows.push(vec![url_btn("💬 Поддержка", u)]);
    }
    rows.push(vec![to_menu()]);
    Screen::new(t, rows)
}

/// `/cabinet`, `/start login`.
pub fn cabinet(url: Option<&str>) -> Screen {
    match url {
        Some(u) => Screen::new(
            "🌐 <b>Личный кабинет</b>\n\nКнопка ниже откроет кабинет на сайте без пароля. Ссылка одноразовая и действует 10 минут.",
            vec![vec![url_btn("🌐 Открыть личный кабинет", u)], vec![to_menu()]],
        ),
        None => Screen::new(
            "🌐 <b>Личный кабинет</b>\n\nКабинет на сайте пока не подключён — все функции доступны здесь, в боте.",
            vec![vec![to_menu()]],
        ),
    }
}

/// `/admin` (administrators only). `url` — login link for a public site;
/// otherwise `local_url` is shown with SSH tunnel instructions.
pub fn admin_login(url: Option<&str>, local_url: &str, local_port: u16) -> Screen {
    match url {
        Some(u) => Screen::new(
            "🛠 <b>Админка</b>\n\nОдноразовая ссылка для входа, действует 10 минут.",
            vec![vec![url_btn("🛠 Открыть админку", u)]],
        ),
        None => Screen::new(
            format!(
                "🛠 <b>Админка</b>\n\nСайт доступен только на сервере. Откройте туннель:\n<code>ssh -L {local_port}:127.0.0.1:{local_port} root@ваш-сервер</code>\nи перейдите по одноразовой ссылке (10 минут):\n<code>{}</code>",
                esc(local_url)
            ),
            vec![],
        ),
    }
}

/// A domain error shown in the menu message, with a way back.
pub fn error(message: &str, back_to: Callback) -> Screen {
    Screen::new(format!("⚠️ {}", esc(message)), vec![vec![back(back_to)]])
}

/// «No active subscription» with the way to buy one.
pub fn need_subscription(message: &str) -> Screen {
    Screen::new(
        format!("⚠️ {}", esc(message)),
        vec![
            vec![btn("⭐ Подписка", Callback::Menu(Section::Sub))],
            vec![to_menu()],
        ],
    )
}

/// Device limit reached.
pub fn device_limit(message: &str, can_upgrade: bool) -> Screen {
    let mut rows = vec![];
    if can_upgrade {
        rows.push(vec![btn(
            "⬆️ Тариф с большим числом устройств",
            Callback::Menu(Section::Sub),
        )]);
    }
    rows.push(vec![btn("« Устройства", Callback::Menu(Section::Devices))]);
    Screen::new(format!("⚠️ {}", esc(message)), rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyqorix_portal_core::domain::User;

    fn user() -> User {
        User {
            id: 1,
            tg_id: 42,
            username: Some("ivan".into()),
            first_name: Some("Иван".into()),
            last_name: None,
            created_at: 0,
            last_seen_at: 0,
            referrer_id: None,
            ref_code: "abcd1234".into(),
            balance: Money::rubles(150),
            blocked: false,
            blocked_reason: None,
            is_admin: false,
            bot_blocked: false,
            trial_used: false,
            welcome_bonus_paid: false,
        }
    }

    // 2026-10-13 00:00 UTC; expires 2026-11-12 00:00 UTC.
    const EXPIRES: i64 = 1_794_441_600;

    fn overview(sub: Option<SubscriptionView>, devices: usize) -> AccountOverview {
        AccountOverview {
            user: user(),
            balance: Money::rubles(150),
            trial_available: sub.is_none(),
            subscription: sub,
            devices: (0..devices)
                .map(|i| DeviceView {
                    id: format!("dev-{i}"),
                    name: format!("<Телефон {i}>"),
                    platform: if i % 2 == 0 {
                        Platform::Nyqorix
                    } else {
                        Platform::Wireguard
                    },
                    created_at: EXPIRES,
                    last_profile_at: EXPIRES,
                    suspended: false,
                })
                .collect(),
        }
    }

    fn standard(active: bool, trial: bool) -> SubscriptionView {
        SubscriptionView {
            plan: "standard".into(),
            plan_name: "Стандарт".into(),
            devices_limit: 3,
            expires_at: EXPIRES,
            days_left: if active { 30 } else { 0 },
            active,
            auto_renew: false,
            is_trial: trial,
            devices_suspended: !active,
        }
    }

    fn plans() -> Vec<PlanView> {
        vec![
            PlanView {
                id: "standard".into(),
                name: "Стандарт".into(),
                devices: 3,
                prices: vec![(1, Money::rubles(199)), (3, Money::rubles(549))],
                active: true,
                sort: 0,
            },
            PlanView {
                id: "premium".into(),
                name: "Премиум".into(),
                devices: 5,
                prices: vec![(1, Money::rubles(299))],
                active: true,
                sort: 1,
            },
        ]
    }

    fn data(s: &Screen) -> Vec<String> {
        s.keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| b.callback_data.clone())
            .collect()
    }

    #[test]
    fn main_menu_matches_the_design() {
        let s = Settings::default();
        let o = overview(Some(standard(true, false)), 2);
        let m = main_menu(&o, &s, Some("https://vpn.example.com/auth/link?t=x"), false);
        assert!(m.text.starts_with("🛡 <b>Nyqorix VPN</b>"), "{}", m.text);
        assert!(
            m.text
                .contains("Подписка: <b>Стандарт</b> · до 12.11.2026 (ещё 30 дн.)"),
            "{}",
            m.text
        );
        assert!(
            m.text
                .contains("Баланс: <b>150\u{a0}₽</b> · Устройства: 2 из 3"),
            "{}",
            m.text
        );
        assert_eq!(
            data(&m),
            ["m:topup", "m:sub", "m:dev", "m:ref", "m:app", "m:help"]
        );
        let urls: Vec<_> = m
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| b.url.clone())
            .collect();
        assert_eq!(urls, ["https://vpn.example.com/auth/link?t=x"]);
        // Without a public site there is no cabinet button.
        let m = main_menu(&o, &s, None, false);
        assert!(m
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .all(|b| b.url.is_none()));
        // No subscription; the trial is offered; welcome text first.
        let o = overview(None, 0);
        let m = main_menu(&o, &s, None, true);
        assert!(m.text.starts_with("Добро пожаловать"));
        assert!(m.text.contains("Подписка: нет активной подписки"));
        assert!(m.text.contains("Пробный период на 3 дн."));
        // Trial and expired variants.
        let m = main_menu(&overview(Some(standard(true, true)), 0), &s, None, false);
        assert!(m.text.contains("(пробный период)"));
        let m = main_menu(&overview(Some(standard(false, false)), 1), &s, None, false);
        assert!(m.text.contains("истекла 12.11.2026") && m.text.contains("приостановлены"));
    }

    #[test]
    fn device_names_are_escaped() {
        let o = overview(Some(standard(true, false)), 2);
        let d = devices(&o);
        assert!(d.text.contains("&lt;Телефон 0&gt;") && !d.text.contains("<Телефон"));
        assert!(data(&d).contains(&"dv:dev-0".to_string()));
        assert!(data(&d).contains(&"dv:add".to_string()));
        let one = device(&o.devices[1], &Settings::default());
        assert!(one.text.contains("&lt;Телефон 1&gt;") && one.text.contains("WireGuard"));
        assert_eq!(
            data(&one),
            ["dv:re:dev-1", "dv:rn:dev-1", "dv:del:dev-1", "m:dev"]
        );
        assert_eq!(
            data(&reissue_confirm(&o.devices[0])),
            ["dv:re!:dev-0", "dv:dev-0"]
        );
        assert_eq!(
            data(&delete_confirm(&o.devices[0])),
            ["dv:del!:dev-0", "dv:dev-0"]
        );
        // Without a subscription: no «add», a way to subscribe instead.
        let d = devices(&overview(None, 0));
        assert_eq!(data(&d), ["m:sub", "m:main"]);
    }

    #[test]
    fn subscription_screens() {
        let s = Settings::default();
        let sc = subscription(&overview(None, 0), &plans(), &s);
        assert_eq!(
            data(&sc),
            ["trial", "sub:buy:standard", "sub:buy:premium", "m:main"]
        );
        assert!(sc.text.contains("от 199\u{a0}₽ в месяц"));
        let sc = subscription(&overview(Some(standard(true, false)), 0), &plans(), &s);
        assert_eq!(
            data(&sc),
            [
                "sub:buy:standard",
                "sub:upq:premium",
                "sub:auto:1",
                "m:main"
            ]
        );
        let sc = plan_terms(&plans()[0], &overview(Some(standard(true, false)), 0), &s);
        assert_eq!(data(&sc), ["sub:q:standard:1", "sub:q:standard:3", "m:sub"]);
        assert!(sc.text.contains("добавится к текущей подписке"));
        let labels: Vec<_> = sc
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .map(|b| b.text.clone())
            .collect();
        assert_eq!(labels[1], "3 месяца — 549\u{a0}₽ · 183\u{a0}₽/мес.");
    }

    #[test]
    fn quote_shows_kind_price_and_top_up_path() {
        let s = Settings::default();
        let mut q = Quote {
            kind: QuoteKind::Renew,
            plan: "standard".into(),
            plan_name: "Стандарт".into(),
            months: 3,
            price: Money::rubles(549),
            balance: Money::rubles(600),
            balance_after: Money::rubles(51),
            starts_at: EXPIRES,
            expires_at: EXPIRES + 90 * 86_400,
        };
        let sc = quote(&q, Some("Стандарт"), &s);
        assert!(sc.text.contains("Продление подписки"));
        assert!(sc.text.contains("К оплате: <b>549\u{a0}₽</b>"));
        assert_eq!(data(&sc), ["sub:ok:standard:3", "sub:buy:standard"]);
        q.balance = Money::rubles(150);
        q.balance_after = Money::rubles(-399);
        let sc = quote(&q, Some("Стандарт"), &s);
        assert!(
            sc.text.contains("Не хватает <b>399\u{a0}₽</b>"),
            "{}",
            sc.text
        );
        assert_eq!(data(&sc), ["tp:39900", "m:topup", "sub:buy:standard"]);
        q.kind = QuoteKind::Upgrade;
        q.plan = "premium".into();
        q.plan_name = "Премиум".into();
        q.months = 0;
        q.price = Money::rubles(84);
        q.balance_after = Money::rubles(66);
        let sc = quote(&q, Some("Стандарт"), &s);
        assert!(
            sc.text.contains("Повышение тарифа") && sc.text.contains("Стандарт → <b>Премиум</b>")
        );
        assert_eq!(data(&sc), ["sub:up:premium", "m:sub"]);
    }

    #[test]
    fn topup_screens() {
        let s = Settings::default();
        let sc = topup(Money::rubles(150), &s);
        assert_eq!(
            data(&sc),
            [
                "tp:10000",
                "tp:30000",
                "tp:50000",
                "tp:100000",
                "tp:custom",
                "m:main"
            ]
        );
        let m = Methods {
            stars: true,
            cryptobot: true,
            crypto_assets: vec!["USDT".into(), "TON".into()],
        };
        let sc = topup_methods(Money::rubles(300), &m, &s);
        assert!(sc.text.contains("200 ⭐") && sc.text.contains("1,50\u{a0}₽"));
        assert_eq!(data(&sc), ["tp:30000:stars", "tp:30000:cb", "m:topup"]);
        let none = Methods {
            stars: false,
            cryptobot: false,
            crypto_assets: vec![],
        };
        let sc = topup_methods(Money::rubles(300), &none, &s);
        assert!(sc.text.contains("недоступно"));
        assert_eq!(data(&sc), ["m:topup"]);
    }

    #[test]
    fn referral_app_help() {
        let s = Settings::default();
        let st = ReferralStats {
            link_code: "abcd1234".into(),
            invited: 3,
            paid: 1,
            earned: Money::rubles(30),
        };
        let sc = referral(&st, "https://t.me/bot?start=ref_abcd1234", "", &s);
        assert!(sc
            .text
            .contains("<code>https://t.me/bot?start=ref_abcd1234</code>"));
        assert!(sc.text.contains("Приглашено: <b>3</b>"));
        let share = sc.keyboard.inline_keyboard[0][0].url.clone().unwrap();
        assert!(share.starts_with("https://t.me/share/url?url=https%3A%2F%2Ft.me%2Fbot"));
        let sc = app(
            &s,
            &ApkSource::File,
            Some("https://vpn.example.com/download"),
        );
        assert_eq!(data(&sc), ["app:apk", "m:main"]);
        let sc = app(&s, &ApkSource::None, None);
        assert!(sc.text.contains("скоро появится"));
        let sc = help(&s);
        assert!(sc.text.contains("Поддержка: @Nyqorix_vpn"));
        assert_eq!(
            sc.keyboard.inline_keyboard[0][0].url.as_deref(),
            Some("https://t.me/Nyqorix_vpn")
        );
    }

    #[test]
    fn every_button_fits_telegram_limits() {
        let s = Settings::default();
        let o = overview(Some(standard(true, false)), 3);
        for sc in [
            main_menu(&o, &s, Some("https://x"), true),
            topup(o.balance, &s),
            subscription(&o, &plans(), &s),
            devices(&o),
            device_platforms(),
            help(&s),
        ] {
            assert!(sc.text.chars().count() <= 4096);
            for b in sc.keyboard.inline_keyboard.iter().flatten() {
                assert!(!b.text.is_empty());
                assert!(b.callback_data.is_some() || b.url.is_some());
            }
        }
    }
}

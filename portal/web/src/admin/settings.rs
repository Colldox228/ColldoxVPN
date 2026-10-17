//! `/admin/settings`: the runtime settings of design §6. Bot texts are
//! edited on `/admin/bot`, the application release on `/admin/app`.
//! Validation is the core's ([`Settings::validate`]); an invalid form is
//! shown again with the submitted values and the error.

use askama::Template;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use nyqorix_portal_core::domain::Settings;
use nyqorix_portal_core::{AppState, Money};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{Admin, AdminCtx, AdminForm};
use crate::ctx::{Ctx, FlashKind};
use crate::render::{page_status, portal_error_page, redirect_flash};

/// The form as typed (strings), so that it can be shown again unchanged.
#[derive(Deserialize, Debug, Clone, Default)]
pub(crate) struct SettingsForm {
    #[serde(default)]
    pub trial_days: String,
    #[serde(default)]
    pub grace_hours: String,
    #[serde(default)]
    pub referral_percent: String,
    #[serde(default)]
    pub welcome_bonus: String,
    #[serde(default)]
    pub stars_rate: String,
    #[serde(default)]
    pub topup_amounts: String,
    #[serde(default)]
    pub topup_min: String,
    #[serde(default)]
    pub topup_max: String,
    #[serde(default)]
    pub profile_ttl: String,
    #[serde(default)]
    pub maintenance: String,
    #[serde(default)]
    pub registration_open: String,
    #[serde(default)]
    pub support_contact: String,
    #[serde(default)]
    pub brand_name: String,
    #[serde(default)]
    pub brand_tg: String,
    #[serde(default)]
    pub timezone: String,
}

/// `150`, `1,50`, `50 000` as typed in money fields.
pub(crate) fn money_input(m: Money) -> String {
    m.format_amount().replace('\u{a0}', " ")
}

impl SettingsForm {
    pub(crate) fn from_settings(s: &Settings) -> Self {
        Self {
            trial_days: s.trial_days.to_string(),
            grace_hours: s.grace_hours.to_string(),
            referral_percent: s.referral_percent.to_string(),
            welcome_bonus: money_input(s.welcome_bonus()),
            stars_rate: money_input(Money::from_minor(s.stars_rate_minor)),
            topup_amounts: s
                .topup_amounts()
                .into_iter()
                .map(money_input)
                .collect::<Vec<_>>()
                .join("; "),
            topup_min: money_input(s.topup_min()),
            topup_max: money_input(s.topup_max()),
            profile_ttl: s.profile_message_ttl_min.to_string(),
            maintenance: if s.maintenance { "1" } else { "" }.into(),
            registration_open: if s.registration_open { "1" } else { "" }.into(),
            support_contact: s.support_contact.clone(),
            brand_name: s.brand_name.clone(),
            brand_tg: s.brand_tg.clone(),
            timezone: s.timezone_offset_min.to_string(),
        }
    }

    /// The JSON patch for [`nyqorix_portal_core::Portal::admin_update_settings`].
    pub(crate) fn to_patch(&self) -> Result<Map<String, Value>, String> {
        fn int(v: &str, what: &str) -> Result<i64, String> {
            v.trim()
                .parse::<i64>()
                .map_err(|_| format!("{what}: целое число"))
        }
        fn uint(v: &str, what: &str) -> Result<i64, String> {
            v.trim()
                .parse::<u32>()
                .map(i64::from)
                .map_err(|_| format!("{what}: целое число от 0"))
        }
        fn money(v: &str, what: &str) -> Result<i64, String> {
            Money::parse_user(v)
                .map(|m| m.minor())
                .map_err(|_| format!("{what}: сумма, например 150 или 1,50"))
        }
        let mut amounts = Vec::new();
        for part in self
            .topup_amounts
            .split([';', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            amounts.push(money(part, "Суммы-кнопки")?);
        }
        let mut m = Map::new();
        m.insert(
            "trial_days".into(),
            json!(uint(&self.trial_days, "Пробный период")?),
        );
        m.insert(
            "grace_hours".into(),
            json!(uint(&self.grace_hours, "Льготный период")?),
        );
        m.insert(
            "referral_percent".into(),
            json!(uint(&self.referral_percent, "Реферальный процент")?),
        );
        m.insert(
            "referral_welcome_bonus_minor".into(),
            json!(money(&self.welcome_bonus, "Приветственный бонус")?),
        );
        m.insert(
            "stars_rate_minor".into(),
            json!(money(&self.stars_rate, "Курс звезды")?),
        );
        m.insert("topup_amounts_minor".into(), json!(amounts));
        m.insert(
            "topup_min_minor".into(),
            json!(money(&self.topup_min, "Минимальное пополнение")?),
        );
        m.insert(
            "topup_max_minor".into(),
            json!(money(&self.topup_max, "Максимальное пополнение")?),
        );
        m.insert(
            "profile_message_ttl_min".into(),
            json!(uint(&self.profile_ttl, "Время жизни сообщения с ключами")?),
        );
        m.insert("maintenance".into(), json!(self.maintenance == "1"));
        m.insert(
            "registration_open".into(),
            json!(self.registration_open == "1"),
        );
        m.insert("support_contact".into(), json!(self.support_contact.trim()));
        m.insert("brand_name".into(), json!(self.brand_name.trim()));
        m.insert("brand_tg".into(), json!(self.brand_tg.trim()));
        m.insert(
            "timezone_offset_min".into(),
            json!(int(&self.timezone, "Часовой пояс")?),
        );
        // Types out of range (e.g. a negative day count) are refused by the
        // core with its own message; keep the numbers within i64 here.
        Ok(m)
    }
}

pub(crate) struct TzOpt {
    pub value: i32,
    pub label: String,
    pub selected: bool,
}

fn tz_label(min: i32) -> String {
    let sign = if min < 0 { '−' } else { '+' };
    let a = min.unsigned_abs();
    let city = match min {
        0 => " · Лондон",
        60 => " · Берлин, Париж",
        120 => " · Калининград, Киев",
        180 => " · Москва",
        240 => " · Самара, Дубай",
        300 => " · Екатеринбург",
        360 => " · Омск, Алматы",
        420 => " · Новосибирск",
        480 => " · Иркутск",
        540 => " · Якутск",
        600 => " · Владивосток",
        660 => " · Магадан",
        720 => " · Камчатка",
        _ => "",
    };
    format!("UTC{sign}{:02}:{:02}{city}", a / 60, a % 60)
}

pub(crate) fn tz_options(current: &str) -> Vec<TzOpt> {
    let cur: Option<i32> = current.trim().parse().ok();
    let mut values: Vec<i32> = (-24..=28).map(|h| h * 30).collect();
    if let Some(c) = cur {
        if !values.contains(&c) && (-720..=840).contains(&c) {
            values.push(c);
            values.sort_unstable();
        }
    }
    values
        .into_iter()
        .map(|v| TzOpt {
            value: v,
            label: tz_label(v),
            selected: cur == Some(v),
        })
        .collect()
}

#[derive(Template)]
#[template(path = "admin/settings.html")]
struct SettingsTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    f: SettingsForm,
    tz: Vec<TzOpt>,
    error: String,
}

fn render(a: &AdminCtx, f: SettingsForm, error: String, status: StatusCode) -> Response {
    let tpl = SettingsTpl {
        ctx: &a.ctx,
        a,
        tz: tz_options(&f.timezone),
        f,
        error,
    };
    page_status(&a.ctx, status, &tpl)
}

/// `GET /admin/settings`
pub(super) async fn show(State(app): State<AppState>, Admin(a): Admin) -> Response {
    match app.portal.settings().await {
        Ok(s) => render(
            &a,
            SettingsForm::from_settings(&s),
            String::new(),
            StatusCode::OK,
        ),
        Err(e) => portal_error_page(&a.ctx, &e),
    }
}

/// `POST /admin/settings`
pub(super) async fn save(
    State(app): State<AppState>,
    AdminForm(a, f): AdminForm<SettingsForm>,
) -> Response {
    let patch = match f.to_patch() {
        Ok(p) => p,
        Err(msg) => return render(&a, f, msg, StatusCode::BAD_REQUEST),
    };
    match app.portal.admin_update_settings(a.user(), &patch).await {
        Ok(_) => redirect_flash(
            &a.ctx,
            "/admin/settings",
            FlashKind::Ok,
            "Настройки сохранены и уже действуют.",
        ),
        Err(e) => render(&a, f, e.user_message(), StatusCode::BAD_REQUEST),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_roundtrip() {
        let s = Settings::default();
        let f = SettingsForm::from_settings(&s);
        assert_eq!(f.stars_rate, "1,50");
        assert_eq!(f.topup_amounts, "100; 300; 500; 1 000");
        assert_eq!(f.topup_max, "50 000");
        let patch = f.to_patch().unwrap();
        assert_eq!(patch["stars_rate_minor"], json!(150));
        assert_eq!(
            patch["topup_amounts_minor"],
            json!([10_000, 30_000, 50_000, 100_000])
        );
        assert_eq!(patch["registration_open"], json!(true));
        assert_eq!(patch["maintenance"], json!(false));
        assert_eq!(patch["timezone_offset_min"], json!(180));
        let mut bad = f.clone();
        bad.trial_days = "три".into();
        assert!(bad.to_patch().unwrap_err().contains("Пробный период"));
        let mut bad = f;
        bad.topup_amounts = "100; abc".into();
        assert!(bad.to_patch().unwrap_err().contains("Суммы-кнопки"));
        assert_eq!(tz_label(180), "UTC+03:00 · Москва");
        assert_eq!(tz_label(-210), "UTC−03:30");
        let opts = tz_options("345");
        assert!(opts.iter().any(|o| o.value == 345 && o.selected));
    }
}

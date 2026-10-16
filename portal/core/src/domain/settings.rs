//! Runtime settings (design §6 «Настройки»): one row per key in `settings`,
//! JSON values, defaults in code. Changed in the admin panel; cached in
//! memory and refreshed on every change.

use std::collections::BTreeSet;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::users::User;
use super::{admin_actor, Portal, PortalError, PortalResult};
use crate::db::DbResult;
use crate::money::Money;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub trial_days: u32,
    pub grace_hours: u32,
    pub referral_percent: u32,
    pub referral_welcome_bonus_minor: i64,
    pub stars_rate_minor: i64,
    pub topup_amounts_minor: Vec<i64>,
    pub topup_min_minor: i64,
    pub topup_max_minor: i64,
    pub profile_message_ttl_min: u32,
    pub support_contact: String,
    pub welcome_text: String,
    pub help_text: String,
    pub terms_text: String,
    pub paysupport_text: String,
    pub maintenance: bool,
    pub maintenance_text: String,
    pub registration_open: bool,
    pub timezone_offset_min: i32,
    pub app_version: String,
    pub app_changelog: String,
    /// File name in `data_dir/downloads`.
    pub app_file: String,
    pub app_sha256: String,
    pub app_size: i64,
    pub app_external_url: String,
    pub brand_name: String,
    pub brand_tg: String,
}

pub const DEFAULT_WELCOME: &str = "Добро пожаловать в Nyqorix VPN!\n\nБыстрый и надёжный VPN: \
приложение Nyqorix VPN для Android и официальное приложение WireGuard для iPhone, iPad, \
Windows, macOS и Linux.\n\nОформите пробный период или подписку, добавьте устройство — \
и подключайтесь.";
pub const DEFAULT_HELP: &str =
    "Как начать:\n1. Оформите подписку (или пробный период) в разделе «Подписка».\n\
2. В разделе «Устройства» добавьте устройство и выберите приложение.\n\
3. Отсканируйте QR-код или откройте файл профиля в приложении.\n\n\
Сообщение с ключами удаляется через несколько минут — сохраните профиль сразу. \
Потеряли профиль — нажмите «Перевыпустить» у устройства.\n\nВопросы — в поддержку.";
pub const DEFAULT_TERMS: &str = "Условия использования Nyqorix VPN\n\n\
1. Подписка даёт доступ к VPN на оплаченный срок для указанного в тарифе числа устройств.\n\
2. Оплата — с баланса; баланс пополняется звёздами Telegram или через CryptoBot. \
Средства на балансе не сгорают.\n\
3. Запрещено использовать сервис для действий, нарушающих закон, рассылки спама и атак на \
другие сети. За нарушение доступ может быть заблокирован.\n\
4. Мы не храним историю посещённых сайтов. Технические данные (время подключения, объём \
трафика) используются только для работы сервиса.\n\
5. Сервис предоставляется «как есть»; при сбоях по нашей вине срок подписки продлевается.";
pub const DEFAULT_PAYSUPPORT: &str = "Вопросы по оплате: напишите в поддержку, указав дату \
и сумму платежа. Если оплата прошла, а баланс не пополнился, — мы проверим платёж и зачислим \
средства или вернём их.";
pub const DEFAULT_MAINTENANCE: &str = "Идут технические работы. Подключение к VPN работает, \
но бот временно не принимает команды. Пожалуйста, зайдите чуть позже.";

impl Default for Settings {
    fn default() -> Self {
        Self {
            trial_days: 3,
            grace_hours: 0,
            referral_percent: 10,
            referral_welcome_bonus_minor: 5000,
            stars_rate_minor: 150,
            topup_amounts_minor: vec![10_000, 30_000, 50_000, 100_000],
            topup_min_minor: 5000,
            topup_max_minor: 5_000_000,
            profile_message_ttl_min: 15,
            support_contact: "@Nyqorix_vpn".into(),
            welcome_text: DEFAULT_WELCOME.into(),
            help_text: DEFAULT_HELP.into(),
            terms_text: DEFAULT_TERMS.into(),
            paysupport_text: DEFAULT_PAYSUPPORT.into(),
            maintenance: false,
            maintenance_text: DEFAULT_MAINTENANCE.into(),
            registration_open: true,
            timezone_offset_min: 180,
            app_version: String::new(),
            app_changelog: String::new(),
            app_file: String::new(),
            app_sha256: String::new(),
            app_size: 0,
            app_external_url: String::new(),
            brand_name: "Nyqorix VPN".into(),
            brand_tg: "@Nyqorix_vpn".into(),
        }
    }
}

fn text_ok(s: &str, max_chars: usize) -> bool {
    s.chars().count() <= max_chars && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\r')
}

fn line_ok(s: &str, max_chars: usize) -> bool {
    s.chars().count() <= max_chars && !s.chars().any(char::is_control)
}

impl Settings {
    /// Every key (as stored).
    pub fn keys() -> Vec<String> {
        match serde_json::to_value(Settings::default()) {
            Ok(Value::Object(m)) => m.keys().cloned().collect(),
            _ => vec![],
        }
    }

    pub fn topup_amounts(&self) -> Vec<Money> {
        self.topup_amounts_minor
            .iter()
            .map(|&m| Money::from_minor(m))
            .collect()
    }

    pub fn topup_min(&self) -> Money {
        Money::from_minor(self.topup_min_minor)
    }

    pub fn topup_max(&self) -> Money {
        Money::from_minor(self.topup_max_minor)
    }

    pub fn welcome_bonus(&self) -> Money {
        Money::from_minor(self.referral_welcome_bonus_minor)
    }

    /// Russian message for the first invalid value.
    pub fn validate(&self) -> Result<(), String> {
        let mut errs = Vec::new();
        if self.trial_days > 90 {
            errs.push("Пробный период: от 0 до 90 дней");
        }
        if self.grace_hours > 168 {
            errs.push("Льготный период: от 0 до 168 часов");
        }
        if self.referral_percent > 50 {
            errs.push("Реферальный процент: от 0 до 50");
        }
        if !(0..=10_000_000).contains(&self.referral_welcome_bonus_minor) {
            errs.push("Приветственный бонус: от 0 до 100 000 ₽");
        }
        if !(1..=1_000_000).contains(&self.stars_rate_minor) {
            errs.push("Курс звезды: от 0,01 до 10 000 ₽");
        }
        if !(100..=100_000_000).contains(&self.topup_min_minor)
            || !(100..=100_000_000).contains(&self.topup_max_minor)
            || self.topup_min_minor > self.topup_max_minor
        {
            errs.push(
                "Пополнение: минимум от 1 ₽, максимум до 1 000 000 ₽, минимум не больше максимума",
            );
        }
        if self.topup_amounts_minor.is_empty()
            || self.topup_amounts_minor.len() > 8
            || self
                .topup_amounts_minor
                .iter()
                .any(|a| *a < self.topup_min_minor || *a > self.topup_max_minor)
        {
            errs.push("Суммы-кнопки: от 1 до 8 сумм в пределах минимума и максимума");
        }
        if !(1..=1440).contains(&self.profile_message_ttl_min) {
            errs.push("Время жизни сообщения с ключами: от 1 до 1440 минут");
        }
        if !(-720..=840).contains(&self.timezone_offset_min) {
            errs.push("Часовой пояс: смещение от -720 до 840 минут");
        }
        if !line_ok(&self.support_contact, 64) || !line_ok(&self.brand_tg, 64) {
            errs.push("Контакты: до 64 символов в одну строку");
        }
        if self.brand_name.trim().is_empty() || !line_ok(&self.brand_name, 64) {
            errs.push("Название: от 1 до 64 символов");
        }
        for t in [
            &self.welcome_text,
            &self.help_text,
            &self.terms_text,
            &self.paysupport_text,
            &self.maintenance_text,
            &self.app_changelog,
        ] {
            if !text_ok(t, 3500) {
                errs.push("Тексты: до 3500 символов");
                break;
            }
        }
        if !line_ok(&self.app_version, 32) {
            errs.push("Версия приложения: до 32 символов");
        }
        if !self.app_file.is_empty()
            && (self.app_file.len() > 128
                || self.app_file.starts_with('.')
                || !self
                    .app_file
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
        {
            errs.push("Имя файла приложения: латиница, цифры, точка, _ и -");
        }
        if !self.app_sha256.is_empty()
            && (self.app_sha256.len() != 64
                || !self
                    .app_sha256
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
        {
            errs.push("SHA-256: 64 шестнадцатеричных символа в нижнем регистре");
        }
        if self.app_size < 0 {
            errs.push("Размер файла не может быть отрицательным");
        }
        if !self.app_external_url.is_empty()
            && (!self.app_external_url.starts_with("https://")
                || !line_ok(&self.app_external_url, 512)
                || self.app_external_url.contains(['"', '<', '>', ' ']))
        {
            errs.push("Внешняя ссылка на приложение: https://…");
        }
        match errs.first() {
            Some(e) => Err((*e).to_string()),
            None => Ok(()),
        }
    }
}

/// Defaults overlaid with stored rows; a stored value of the wrong type is
/// ignored (with a warning) instead of breaking the portal.
fn load_settings(c: &rusqlite::Connection) -> DbResult<Settings> {
    let mut map = match serde_json::to_value(Settings::default()) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let mut st = c.prepare("SELECT key, value FROM settings")?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<DbResult<Vec<_>>>()?;
    for (k, v) in rows {
        if !map.contains_key(&k) {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&v) else {
            tracing::warn!(key = %k, "setting is not valid JSON; using the default");
            continue;
        };
        let mut trial = map.clone();
        trial.insert(k.clone(), val);
        if serde_json::from_value::<Settings>(Value::Object(trial.clone())).is_ok() {
            map = trial;
        } else {
            tracing::warn!(key = %k, "setting has a wrong type; using the default");
        }
    }
    Ok(serde_json::from_value(Value::Object(map)).unwrap_or_default())
}

impl Portal {
    /// Current settings (cached).
    pub async fn settings(&self) -> PortalResult<Settings> {
        if let Some(s) = self
            .settings_cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return Ok(s);
        }
        let s = self.db().with(load_settings)?;
        *self
            .settings_cache
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(s.clone());
        Ok(s)
    }

    /// Applies `patch` (`key → JSON value`). Unknown keys and invalid
    /// values are refused; only changed keys are written and audited.
    pub async fn admin_update_settings(
        &self,
        admin: &User,
        patch: &Map<String, Value>,
    ) -> PortalResult<Settings> {
        self.require_admin(admin)?;
        let current = self.settings().await?;
        let mut map = match serde_json::to_value(&current) {
            Ok(Value::Object(m)) => m,
            _ => return Err(PortalError::Internal("settings serialisation".into())),
        };
        for (k, v) in patch {
            if !map.contains_key(k) {
                return Err(PortalError::invalid(format!("Неизвестная настройка: {k}")));
            }
            map.insert(k.clone(), v.clone());
        }
        let new: Settings = serde_json::from_value(Value::Object(map.clone()))
            .map_err(|e| PortalError::invalid(format!("Неверное значение настройки: {e}")))?;
        new.validate().map_err(PortalError::InvalidInput)?;
        let old_map = match serde_json::to_value(&current) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        let new_map = match serde_json::to_value(&new) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        let changed: BTreeSet<String> = new_map
            .iter()
            .filter(|(k, v)| old_map.get(*k) != Some(*v))
            .map(|(k, _)| k.clone())
            .collect();
        if changed.is_empty() {
            return Ok(current);
        }
        let now = self.now();
        let actor = admin_actor(admin);
        self.db().tx(|tx| -> PortalResult<()> {
            for k in &changed {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![k, new_map[k].to_string()],
                )?;
            }
            super::audit::insert(
                tx,
                &actor,
                "settings.update",
                None,
                Some(&changed.iter().cloned().collect::<Vec<_>>().join(", ")),
                now,
            )?;
            Ok(())
        })?;
        *self
            .settings_cache
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(new.clone());
        Ok(new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_design() {
        let s = Settings::default();
        assert_eq!(s.trial_days, 3);
        assert_eq!(s.grace_hours, 0);
        assert_eq!(s.referral_percent, 10);
        assert_eq!(s.welcome_bonus(), Money::rubles(50));
        assert_eq!(s.stars_rate_minor, 150);
        assert_eq!(
            s.topup_amounts(),
            vec![
                Money::rubles(100),
                Money::rubles(300),
                Money::rubles(500),
                Money::rubles(1000)
            ]
        );
        assert_eq!(s.topup_min(), Money::rubles(50));
        assert_eq!(s.topup_max(), Money::rubles(50_000));
        assert_eq!(s.profile_message_ttl_min, 15);
        assert_eq!(s.support_contact, "@Nyqorix_vpn");
        assert!(!s.maintenance);
        assert!(s.registration_open);
        assert_eq!(s.timezone_offset_min, 180);
        assert_eq!(s.brand_name, "Nyqorix VPN");
        assert_eq!(s.brand_tg, "@Nyqorix_vpn");
        assert_eq!(s.app_size, 0);
        s.validate().unwrap();
        let keys = Settings::keys();
        assert_eq!(keys.len(), 26);
        for k in [
            "trial_days",
            "referral_welcome_bonus_minor",
            "topup_amounts_minor",
            "paysupport_text",
            "app_external_url",
            "brand_tg",
        ] {
            assert!(keys.contains(&k.to_string()), "{k}");
        }
    }

    #[test]
    fn validation() {
        let ok = Settings::default();
        let bad = |f: &dyn Fn(&mut Settings)| {
            let mut s = ok.clone();
            f(&mut s);
            assert!(s.validate().is_err(), "{s:?}");
        };
        bad(&|s| s.trial_days = 365);
        bad(&|s| s.referral_percent = 80);
        bad(&|s| s.stars_rate_minor = 0);
        bad(&|s| s.topup_min_minor = s.topup_max_minor + 1);
        bad(&|s| s.topup_amounts_minor = vec![1]);
        bad(&|s| s.topup_amounts_minor = vec![]);
        bad(&|s| s.profile_message_ttl_min = 0);
        bad(&|s| s.timezone_offset_min = 900);
        bad(&|s| s.brand_name = String::new());
        bad(&|s| s.app_file = "../etc/passwd".into());
        bad(&|s| s.app_sha256 = "ABC".into());
        bad(&|s| s.app_external_url = "http://x".into());
        bad(&|s| s.support_contact = "a\nb".into());
        bad(&|s| s.welcome_text = "x".repeat(4000));
        let mut s = ok.clone();
        s.welcome_text = "строка 1\nстрока 2".into();
        s.app_file = "nyqorix-1.2.0.apk".into();
        s.app_sha256 = "a".repeat(64);
        s.app_external_url = "https://github.com/x/y/releases/download/v1/app.apk".into();
        s.validate().unwrap();
    }
}

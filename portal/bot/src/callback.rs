//! `callback_data` grammar of the inline buttons (design §8, table
//! «Экраны и данные кнопок»). Every button the bot draws is built from a
//! [`Callback`] and every press is parsed back into one, so the two
//! directions cannot drift apart. All values fit Telegram's 64-byte limit.
//!
//! | Action | data |
//! |---|---|
//! | menu sections | `m:main`, `m:topup`, `m:sub`, `m:dev`, `m:ref`, `m:app`, `m:help` |
//! | free trial | `trial` |
//! | plan → terms | `sub:buy:<plan>` → `sub:q:<plan>:<months>` → `sub:ok:<plan>:<months>` |
//! | upgrade | `sub:upq:<plan>` → `sub:up:<plan>` |
//! | auto-renewal | `sub:auto:1` / `sub:auto:0` |
//! | top-up amount | `tp:<amount_minor>`, `tp:custom` |
//! | top-up method | `tp:<amount_minor>:stars` / `tp:<amount_minor>:cb` |
//! | devices | `dv:<id>`, `dv:add`, `dv:add:nyqorix` / `dv:add:wg`, `dv:re:<id>` → `dv:re!:<id>`, `dv:rn:<id>`, `dv:del:<id>` → `dv:del!:<id>` |
//! | app (bot extension) | `app:apk` — send the APK as a document |

use std::fmt;

use nyqorix_portal_core::domain::Platform;
use nyqorix_portal_core::telegram::MAX_CALLBACK_DATA;
use nyqorix_portal_core::Money;

/// Main menu sections (`m:<section>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Main,
    Topup,
    Sub,
    Devices,
    Referral,
    App,
    Help,
}

impl Section {
    pub fn as_str(self) -> &'static str {
        match self {
            Section::Main => "main",
            Section::Topup => "topup",
            Section::Sub => "sub",
            Section::Devices => "dev",
            Section::Referral => "ref",
            Section::App => "app",
            Section::Help => "help",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "main" => Section::Main,
            "topup" => Section::Topup,
            "sub" => Section::Sub,
            "dev" => Section::Devices,
            "ref" => Section::Referral,
            "app" => Section::App,
            "help" => Section::Help,
            _ => return None,
        })
    }
}

/// Top-up payment method (`tp:<amount>:stars|cb`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TopupMethod {
    Stars,
    CryptoBot,
}

impl TopupMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            TopupMethod::Stars => "stars",
            TopupMethod::CryptoBot => "cb",
        }
    }
}

/// A button press.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Callback {
    Menu(Section),
    Trial,
    /// Terms of a plan (`sub:buy:<plan>`).
    SubBuy(String),
    /// Quote for a plan and term (`sub:q:<plan>:<months>`).
    SubQuote(String, u32),
    /// Confirmed purchase (`sub:ok:<plan>:<months>`).
    SubConfirm(String, u32),
    /// Upgrade quote (`sub:upq:<plan>`).
    SubUpgradeQuote(String),
    /// Confirmed upgrade (`sub:up:<plan>`).
    SubUpgrade(String),
    /// Auto-renewal on/off (`sub:auto:1|0`).
    SubAuto(bool),
    /// Amount chosen (`tp:<amount_minor>`).
    TopupAmount(Money),
    /// «Другая сумма» (`tp:custom`): the amount comes in the next message.
    TopupCustom,
    /// Amount and method chosen (`tp:<amount_minor>:stars|cb`).
    TopupPay(Money, TopupMethod),
    /// Device card (`dv:<id>`).
    Device(String),
    /// Platform choice (`dv:add`).
    DeviceAdd,
    /// Add a device (`dv:add:nyqorix|wg`).
    DeviceAddPlatform(Platform),
    /// Reissue question (`dv:re:<id>`).
    DeviceReissue(String),
    /// Reissue confirmed (`dv:re!:<id>`).
    DeviceReissueConfirm(String),
    /// Rename: the name comes in the next message (`dv:rn:<id>`).
    DeviceRename(String),
    /// Delete question (`dv:del:<id>`).
    DeviceDelete(String),
    /// Delete confirmed (`dv:del!:<id>`).
    DeviceDeleteConfirm(String),
    /// Send the Android APK (`app:apk`).
    AppApk,
}

/// Longest term accepted in callback data (months).
const MAX_MONTHS: u32 = 120;
/// Longest device id accepted in callback data.
const MAX_DEVICE_ID: usize = 48;

/// Plan ids: `[a-z0-9_-]{1,32}` (as the core validates them).
fn valid_plan(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Device ids from the control plane: UUIDs (`[A-Za-z0-9_-]`).
pub fn valid_device_id(s: &str) -> bool {
    (1..=MAX_DEVICE_ID).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && s != "add"
}

fn parse_months(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 3 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|m| (1..=MAX_MONTHS).contains(m))
}

fn parse_amount(s: &str) -> Option<Money> {
    if s.is_empty() || s.len() > 12 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>()
        .ok()
        .filter(|m| *m > 0)
        .map(Money::from_minor)
}

fn plan(s: &str) -> Option<String> {
    valid_plan(s).then(|| s.to_string())
}

fn device(s: &str) -> Option<String> {
    valid_device_id(s).then(|| s.to_string())
}

impl Callback {
    /// Parses `callback_data`; `None` for anything outside the grammar
    /// (old or forged buttons).
    pub fn parse(data: &str) -> Option<Self> {
        if data.is_empty() || data.len() > MAX_CALLBACK_DATA {
            return None;
        }
        if data == "trial" {
            return Some(Callback::Trial);
        }
        if data == "app:apk" {
            return Some(Callback::AppApk);
        }
        if let Some(s) = data.strip_prefix("m:") {
            return Section::parse(s).map(Callback::Menu);
        }
        if let Some(rest) = data.strip_prefix("sub:") {
            let parts: Vec<&str> = rest.split(':').collect();
            return match parts.as_slice() {
                ["buy", p] => plan(p).map(Callback::SubBuy),
                ["q", p, m] => Some(Callback::SubQuote(plan(p)?, parse_months(m)?)),
                ["ok", p, m] => Some(Callback::SubConfirm(plan(p)?, parse_months(m)?)),
                ["upq", p] => plan(p).map(Callback::SubUpgradeQuote),
                ["up", p] => plan(p).map(Callback::SubUpgrade),
                ["auto", "1"] => Some(Callback::SubAuto(true)),
                ["auto", "0"] => Some(Callback::SubAuto(false)),
                _ => None,
            };
        }
        if let Some(rest) = data.strip_prefix("tp:") {
            let parts: Vec<&str> = rest.split(':').collect();
            return match parts.as_slice() {
                ["custom"] => Some(Callback::TopupCustom),
                [a] => parse_amount(a).map(Callback::TopupAmount),
                [a, "stars"] => Some(Callback::TopupPay(parse_amount(a)?, TopupMethod::Stars)),
                [a, "cb"] => Some(Callback::TopupPay(parse_amount(a)?, TopupMethod::CryptoBot)),
                _ => None,
            };
        }
        if let Some(rest) = data.strip_prefix("dv:") {
            if rest == "add" {
                return Some(Callback::DeviceAdd);
            }
            if let Some(p) = rest.strip_prefix("add:") {
                return match p {
                    "nyqorix" => Some(Callback::DeviceAddPlatform(Platform::Nyqorix)),
                    "wg" => Some(Callback::DeviceAddPlatform(Platform::Wireguard)),
                    _ => None,
                };
            }
            if let Some(id) = rest.strip_prefix("re!:") {
                return device(id).map(Callback::DeviceReissueConfirm);
            }
            if let Some(id) = rest.strip_prefix("re:") {
                return device(id).map(Callback::DeviceReissue);
            }
            if let Some(id) = rest.strip_prefix("rn:") {
                return device(id).map(Callback::DeviceRename);
            }
            if let Some(id) = rest.strip_prefix("del!:") {
                return device(id).map(Callback::DeviceDeleteConfirm);
            }
            if let Some(id) = rest.strip_prefix("del:") {
                return device(id).map(Callback::DeviceDelete);
            }
            return device(rest).map(Callback::Device);
        }
        None
    }

    /// The `callback_data` string.
    pub fn data(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for Callback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Callback::Menu(s) => write!(f, "m:{}", s.as_str()),
            Callback::Trial => f.write_str("trial"),
            Callback::SubBuy(p) => write!(f, "sub:buy:{p}"),
            Callback::SubQuote(p, m) => write!(f, "sub:q:{p}:{m}"),
            Callback::SubConfirm(p, m) => write!(f, "sub:ok:{p}:{m}"),
            Callback::SubUpgradeQuote(p) => write!(f, "sub:upq:{p}"),
            Callback::SubUpgrade(p) => write!(f, "sub:up:{p}"),
            Callback::SubAuto(on) => write!(f, "sub:auto:{}", u8::from(*on)),
            Callback::TopupAmount(a) => write!(f, "tp:{}", a.minor()),
            Callback::TopupCustom => f.write_str("tp:custom"),
            Callback::TopupPay(a, m) => write!(f, "tp:{}:{}", a.minor(), m.as_str()),
            Callback::Device(id) => write!(f, "dv:{id}"),
            Callback::DeviceAdd => f.write_str("dv:add"),
            Callback::DeviceAddPlatform(Platform::Nyqorix) => f.write_str("dv:add:nyqorix"),
            Callback::DeviceAddPlatform(Platform::Wireguard) => f.write_str("dv:add:wg"),
            Callback::DeviceReissue(id) => write!(f, "dv:re:{id}"),
            Callback::DeviceReissueConfirm(id) => write!(f, "dv:re!:{id}"),
            Callback::DeviceRename(id) => write!(f, "dv:rn:{id}"),
            Callback::DeviceDelete(id) => write!(f, "dv:del:{id}"),
            Callback::DeviceDeleteConfirm(id) => write!(f, "dv:del!:{id}"),
            Callback::AppApk => f.write_str("app:apk"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    fn all() -> Vec<Callback> {
        let mut v = vec![];
        for s in [
            Section::Main,
            Section::Topup,
            Section::Sub,
            Section::Devices,
            Section::Referral,
            Section::App,
            Section::Help,
        ] {
            v.push(Callback::Menu(s));
        }
        let long_plan = "p".repeat(32);
        v.extend([
            Callback::Trial,
            Callback::SubBuy("standard".into()),
            Callback::SubQuote("premium".into(), 12),
            Callback::SubConfirm(long_plan.clone(), 120),
            Callback::SubUpgradeQuote("premium".into()),
            Callback::SubUpgrade(long_plan),
            Callback::SubAuto(true),
            Callback::SubAuto(false),
            Callback::TopupAmount(Money::rubles(300)),
            Callback::TopupCustom,
            Callback::TopupPay(Money::rubles(50_000), TopupMethod::Stars),
            Callback::TopupPay(Money::from_minor(5050), TopupMethod::CryptoBot),
            Callback::Device(UUID.into()),
            Callback::DeviceAdd,
            Callback::DeviceAddPlatform(Platform::Nyqorix),
            Callback::DeviceAddPlatform(Platform::Wireguard),
            Callback::DeviceReissue(UUID.into()),
            Callback::DeviceReissueConfirm("d".repeat(MAX_DEVICE_ID)),
            Callback::DeviceRename("dev-0001".into()),
            Callback::DeviceDelete(UUID.into()),
            Callback::DeviceDeleteConfirm("d".repeat(MAX_DEVICE_ID)),
            Callback::AppApk,
        ]);
        v
    }

    #[test]
    fn round_trip_and_fits_64_bytes() {
        for c in all() {
            let d = c.data();
            assert!(d.len() <= MAX_CALLBACK_DATA, "{d} is {} bytes", d.len());
            assert_eq!(Callback::parse(&d), Some(c.clone()), "{d}");
        }
    }

    #[test]
    fn exact_design_strings() {
        assert_eq!(Callback::Menu(Section::Main).data(), "m:main");
        assert_eq!(Callback::Menu(Section::Devices).data(), "m:dev");
        assert_eq!(Callback::Menu(Section::Referral).data(), "m:ref");
        assert_eq!(
            Callback::SubQuote("standard".into(), 3).data(),
            "sub:q:standard:3"
        );
        assert_eq!(
            Callback::SubConfirm("standard".into(), 3).data(),
            "sub:ok:standard:3"
        );
        assert_eq!(
            Callback::SubUpgradeQuote("premium".into()).data(),
            "sub:upq:premium"
        );
        assert_eq!(
            Callback::SubUpgrade("premium".into()).data(),
            "sub:up:premium"
        );
        assert_eq!(Callback::SubAuto(true).data(), "sub:auto:1");
        assert_eq!(Callback::TopupAmount(Money::rubles(300)).data(), "tp:30000");
        assert_eq!(
            Callback::TopupPay(Money::rubles(300), TopupMethod::Stars).data(),
            "tp:30000:stars"
        );
        assert_eq!(
            Callback::TopupPay(Money::rubles(300), TopupMethod::CryptoBot).data(),
            "tp:30000:cb"
        );
        assert_eq!(
            Callback::DeviceAddPlatform(Platform::Wireguard).data(),
            "dv:add:wg"
        );
        assert_eq!(
            Callback::DeviceReissueConfirm("x1".into()).data(),
            "dv:re!:x1"
        );
        assert_eq!(
            Callback::DeviceDeleteConfirm("x1".into()).data(),
            "dv:del!:x1"
        );
    }

    #[test]
    fn rejects_garbage() {
        for bad in [
            "",
            "m:",
            "m:nope",
            "sub:buy:",
            "sub:buy:Standard",
            "sub:buy:a b",
            "sub:q:standard",
            "sub:q:standard:0",
            "sub:q:standard:121",
            "sub:q:standard:-1",
            "sub:q:standard:1:2",
            "sub:ok:standard:x",
            "sub:auto:2",
            "tp:",
            "tp:0",
            "tp:-100",
            "tp:12a",
            "tp:100:paypal",
            "tp:9999999999999",
            "dv:",
            "dv:add:ios",
            "dv:re:",
            "dv:del!:a/b",
            "dv:rn:<b>",
            "dv:a:b",
            "trial:1",
            "app:apk:1",
            "x",
        ] {
            assert_eq!(Callback::parse(bad), None, "{bad}");
        }
        assert_eq!(Callback::parse(&format!("dv:{}", "d".repeat(49))), None);
        assert_eq!(Callback::parse(&"m".repeat(65)), None);
    }
}

//! Money: integer minor units (kopecks), never floating point.
//!
//! Formatting follows Russian conventions: thousands are grouped with a
//! no-break space (U+00A0), the decimal separator is a comma, kopecks are
//! shown only when present: `1 299 ₽`, `150,50 ₽`. The no-break space keeps
//! a number and its currency sign on one line in Telegram and on the site;
//! [`Money::to_thin_string`] groups with the typographic thin space
//! (narrow no-break space, U+202F) for typeset pages, and
//! [`Money::to_plain_string`] uses ordinary spaces (logs, CSV).

use std::fmt;
use std::iter::Sum;
use std::ops::{Add, AddAssign, Neg, Sub, SubAssign};

use serde::{Deserialize, Serialize};

/// Minor units per major unit (kopecks per ruble).
pub const MINOR_PER_MAJOR: i64 = 100;
/// Group separator and the space before the currency sign.
pub const NBSP: char = '\u{a0}';
/// Thin group separator (narrow no-break space).
pub const THIN_NBSP: char = '\u{202f}';
/// Currency sign of the portal currency (RUB).
pub const CURRENCY_SIGN: &str = "₽";
/// Largest amount accepted from user input (10 000 000 000 ₽).
pub const MAX_INPUT_MINOR: i64 = 1_000_000_000_000;

/// An amount of money in minor units (kopecks). Serialises as a plain
/// integer.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Money(i64);

impl Money {
    pub const ZERO: Money = Money(0);

    pub const fn from_minor(minor: i64) -> Self {
        Money(minor)
    }

    /// Whole rubles.
    pub const fn rubles(rubles: i64) -> Self {
        Money(rubles * MINOR_PER_MAJOR)
    }

    pub const fn minor(self) -> i64 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }

    pub fn abs(self) -> Self {
        Money(self.0.abs())
    }

    pub fn checked_add(self, o: Money) -> Option<Money> {
        self.0.checked_add(o.0).map(Money)
    }

    pub fn checked_sub(self, o: Money) -> Option<Money> {
        self.0.checked_sub(o.0).map(Money)
    }

    /// Rounds a positive amount up to whole rubles (`150,01 ₽` → `151 ₽`);
    /// zero and negative amounts are returned unchanged.
    pub fn round_up_to_major(self) -> Self {
        if self.0 <= 0 {
            return self;
        }
        Money((self.0 + MINOR_PER_MAJOR - 1) / MINOR_PER_MAJOR * MINOR_PER_MAJOR)
    }

    /// The number without the currency sign: `1 299`, `150,50`, `-50`.
    pub fn format_amount(self) -> String {
        self.format_with(NBSP)
    }

    /// `1 299 ₽` with thin spaces between digit groups (U+202F) and a
    /// no-break space before the sign.
    pub fn to_thin_string(self) -> String {
        format!("{}{NBSP}{CURRENCY_SIGN}", self.format_with(THIN_NBSP))
    }

    /// `1 299 ₽` with ordinary spaces (logs, CSV, plain-text contexts).
    pub fn to_plain_string(self) -> String {
        format!("{} {CURRENCY_SIGN}", self.format_with(' '))
    }

    fn format_with(self, sep: char) -> String {
        let neg = self.0 < 0;
        let abs = self.0.unsigned_abs();
        let major = abs / MINOR_PER_MAJOR as u64;
        let minor = abs % MINOR_PER_MAJOR as u64;
        let digits = major.to_string();
        let mut out = String::with_capacity(digits.len() + 8);
        if neg {
            out.push('-');
        }
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(sep);
            }
            out.push(c);
        }
        if minor != 0 {
            out.push_str(&format!(",{minor:02}"));
        }
        out
    }

    /// Machine format with a dot and two decimals (`300.00`), as payment
    /// APIs expect.
    pub fn to_decimal_string(self) -> String {
        let neg = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        format!(
            "{neg}{}.{:02}",
            abs / MINOR_PER_MAJOR as u64,
            abs % MINOR_PER_MAJOR as u64
        )
    }

    /// Parses a machine decimal (`300`, `300.5`, `300.00`, `-1.25`) as sent
    /// by payment APIs. At most two decimals.
    pub fn parse_decimal(s: &str) -> Option<Money> {
        let s = s.trim();
        let (neg, body) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        let (int, frac) = match body.split_once('.') {
            Some((i, f)) => (i, f),
            None => (body, ""),
        };
        if int.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if body.contains('.') && (frac.is_empty() || frac.len() > 2) {
            return None;
        }
        if !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let major: i64 = int.parse().ok()?;
        let mut minor: i64 = if frac.is_empty() {
            0
        } else {
            frac.parse().ok()?
        };
        if frac.len() == 1 {
            minor *= 10;
        }
        let v = major.checked_mul(MINOR_PER_MAJOR)?.checked_add(minor)?;
        Some(Money(if neg { -v } else { v }))
    }

    /// Parses an amount typed by a user: `150`, `150.5`, `150,50`,
    /// `1 299`, `1 299,00 ₽`, `300 руб`. Negative amounts, more than two
    /// decimals and amounts above [`MAX_INPUT_MINOR`] are rejected.
    pub fn parse_user(input: &str) -> Result<Money, MoneyParseError> {
        let mut s = input.trim().to_lowercase();
        for suffix in ["₽", "руб.", "руб", "р.", "р", "rub"] {
            if let Some(rest) = s.strip_suffix(suffix) {
                s = rest.trim_end().to_string();
                break;
            }
        }
        if s.is_empty() {
            return Err(MoneyParseError::Empty);
        }
        let mut major: i64 = 0;
        let mut frac = String::new();
        let mut seen_sep = false;
        let mut seen_digit = false;
        for c in s.chars() {
            match c {
                '0'..='9' if !seen_sep => {
                    seen_digit = true;
                    major = major
                        .checked_mul(10)
                        .and_then(|m| m.checked_add(c as i64 - '0' as i64))
                        .ok_or(MoneyParseError::TooLarge)?;
                    if major > MAX_INPUT_MINOR / MINOR_PER_MAJOR {
                        return Err(MoneyParseError::TooLarge);
                    }
                }
                '0'..='9' => {
                    frac.push(c);
                    if frac.len() > 2 {
                        return Err(MoneyParseError::TooManyDecimals);
                    }
                }
                '.' | ',' if !seen_sep && seen_digit => seen_sep = true,
                ' ' | '\u{a0}' | '\u{202f}' | '\u{2009}' | '\'' if !seen_sep && seen_digit => {}
                '-' | '−' => return Err(MoneyParseError::Negative),
                _ => return Err(MoneyParseError::Invalid),
            }
        }
        if !seen_digit || (seen_sep && frac.is_empty()) {
            return Err(MoneyParseError::Invalid);
        }
        let mut minor: i64 = if frac.is_empty() {
            0
        } else {
            frac.parse().map_err(|_| MoneyParseError::Invalid)?
        };
        if frac.len() == 1 {
            minor *= 10;
        }
        let v = major * MINOR_PER_MAJOR + minor;
        if v > MAX_INPUT_MINOR {
            return Err(MoneyParseError::TooLarge);
        }
        Ok(Money(v))
    }
}

impl fmt::Display for Money {
    /// `1 299 ₽` (no-break spaces).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{NBSP}{CURRENCY_SIGN}", self.format_amount())
    }
}

impl Add for Money {
    type Output = Money;
    fn add(self, o: Money) -> Money {
        Money(self.0 + o.0)
    }
}

impl Sub for Money {
    type Output = Money;
    fn sub(self, o: Money) -> Money {
        Money(self.0 - o.0)
    }
}

impl Neg for Money {
    type Output = Money;
    fn neg(self) -> Money {
        Money(-self.0)
    }
}

impl AddAssign for Money {
    fn add_assign(&mut self, o: Money) {
        self.0 += o.0;
    }
}

impl SubAssign for Money {
    fn sub_assign(&mut self, o: Money) {
        self.0 -= o.0;
    }
}

impl Sum for Money {
    fn sum<I: Iterator<Item = Money>>(iter: I) -> Money {
        iter.fold(Money::ZERO, |a, b| a + b)
    }
}

/// Why an amount typed by a user was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MoneyParseError {
    #[error("Введите сумму, например 300")]
    Empty,
    #[error("Не понял сумму. Введите число, например 300 или 150,50")]
    Invalid,
    #[error("Сумма не может быть отрицательной")]
    Negative,
    #[error("Не больше двух знаков после запятой")]
    TooManyDecimals,
    #[error("Слишком большая сумма")]
    TooLarge,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(m: Money) -> String {
        m.to_plain_string()
    }

    #[test]
    fn formatting() {
        assert_eq!(plain(Money::rubles(1299)), "1 299 ₽");
        assert_eq!(plain(Money::from_minor(15050)), "150,50 ₽");
        assert_eq!(plain(Money::from_minor(15005)), "150,05 ₽");
        assert_eq!(plain(Money::ZERO), "0 ₽");
        assert_eq!(plain(Money::rubles(150)), "150 ₽");
        assert_eq!(plain(Money::rubles(50_000)), "50 000 ₽");
        assert_eq!(plain(Money::rubles(1_234_567)), "1 234 567 ₽");
        assert_eq!(plain(Money::from_minor(-5000)), "-50 ₽");
        assert_eq!(plain(Money::from_minor(-123_456)), "-1 234,56 ₽");
        // Display uses no-break spaces.
        assert_eq!(Money::rubles(1299).to_string(), "1\u{a0}299\u{a0}₽");
        assert_eq!(Money::from_minor(15050).to_string(), "150,50\u{a0}₽");
        assert_eq!(Money::rubles(1299).format_amount(), "1\u{a0}299");
        assert_eq!(Money::rubles(1299).to_thin_string(), "1\u{202f}299\u{a0}₽");
        assert_eq!(
            Money::from_minor(123_456_789).to_thin_string(),
            "1\u{202f}234\u{202f}567,89\u{a0}₽"
        );
        assert_eq!(Money::from_minor(15050).to_thin_string(), "150,50\u{a0}₽");
        // Every format parses back.
        for m in [0, 5, 15_050, 129_900, 123_456_789] {
            let m = Money::from_minor(m);
            for s in [m.to_string(), m.to_thin_string(), m.to_plain_string()] {
                assert_eq!(Money::parse_user(&s), Ok(m), "{s}");
            }
            assert_eq!(Money::parse_decimal(&m.to_decimal_string()), Some(m));
        }
        assert_eq!(Money::rubles(300).to_decimal_string(), "300.00");
        assert_eq!(Money::from_minor(205).to_decimal_string(), "2.05");
        assert_eq!(Money::from_minor(-205).to_decimal_string(), "-2.05");
        assert_eq!(
            serde_json::to_string(&Money::from_minor(15050)).unwrap(),
            "15050"
        );
    }

    #[test]
    fn parsing_user_input() {
        let ok = |s: &str, minor: i64| assert_eq!(Money::parse_user(s), Ok(Money(minor)), "{s}");
        ok("150", 15_000);
        ok("150.5", 15_050);
        ok("150,50", 15_050);
        ok("150,05", 15_005);
        ok(" 300 ", 30_000);
        ok("1 299", 129_900);
        ok("1\u{a0}299,00 ₽", 129_900);
        ok("300₽", 30_000);
        ok("300 руб", 30_000);
        ok("300 р.", 30_000);
        ok("0", 0);
        ok("10000000000", MAX_INPUT_MINOR);
        assert_eq!(Money::parse_user(""), Err(MoneyParseError::Empty));
        assert_eq!(Money::parse_user("₽"), Err(MoneyParseError::Empty));
        assert_eq!(Money::parse_user("-5"), Err(MoneyParseError::Negative));
        assert_eq!(
            Money::parse_user("1,299"),
            Err(MoneyParseError::TooManyDecimals)
        );
        assert_eq!(Money::parse_user("abc"), Err(MoneyParseError::Invalid));
        assert_eq!(Money::parse_user("1e3"), Err(MoneyParseError::Invalid));
        assert_eq!(Money::parse_user("150."), Err(MoneyParseError::Invalid));
        assert_eq!(Money::parse_user(".5"), Err(MoneyParseError::Invalid));
        assert_eq!(Money::parse_user("1.2.3"), Err(MoneyParseError::Invalid));
        assert_eq!(
            Money::parse_user("10000000001"),
            Err(MoneyParseError::TooLarge)
        );
        assert_eq!(
            Money::parse_user("99999999999999999999999"),
            Err(MoneyParseError::TooLarge)
        );
    }

    #[test]
    fn parsing_api_decimals() {
        assert_eq!(Money::parse_decimal("300"), Some(Money(30_000)));
        assert_eq!(Money::parse_decimal("300.5"), Some(Money(30_050)));
        assert_eq!(Money::parse_decimal("300.00"), Some(Money(30_000)));
        assert_eq!(Money::parse_decimal("-1.25"), Some(Money(-125)));
        assert_eq!(Money::parse_decimal("1.255"), None);
        assert_eq!(Money::parse_decimal("1,25"), None);
        assert_eq!(Money::parse_decimal("1."), None);
        assert_eq!(Money::parse_decimal(""), None);
        assert_eq!(Money::parse_decimal("abc"), None);
    }

    #[test]
    fn arithmetic_and_rounding() {
        assert_eq!(Money(15_001).round_up_to_major(), Money(15_100));
        assert_eq!(Money(15_000).round_up_to_major(), Money(15_000));
        assert_eq!(Money(1).round_up_to_major(), Money(100));
        assert_eq!(Money(0).round_up_to_major(), Money(0));
        assert_eq!(Money(-150).round_up_to_major(), Money(-150));
        assert_eq!(Money(100) + Money(50) - Money(30), Money(120));
        assert_eq!(-Money(5), Money(-5));
        assert_eq!(
            [Money(1), Money(2), Money(3)].into_iter().sum::<Money>(),
            Money(6)
        );
        assert_eq!(Money(i64::MAX).checked_add(Money(1)), None);
        let mut m = Money(10);
        m += Money(5);
        m -= Money(3);
        assert_eq!(m, Money(12));
    }
}

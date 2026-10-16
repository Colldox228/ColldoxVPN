//! Telegram Stars (currency `XTR`, design §6 «Пополнение»).
//!
//! Stars for an amount: `ceil(amount_minor / stars_rate_minor)` (by default
//! 1 ⭐ = 1,50 ₽). Invoices go out with an empty `provider_token`.

use crate::money::Money;
use crate::telegram::types::{InvoiceParams, LabeledPrice};

/// Currency code of Telegram Stars.
pub const CURRENCY: &str = "XTR";
/// `title` of top-up invoices.
pub const INVOICE_TITLE: &str = "Пополнение баланса";
/// Label of the single price line.
pub const PRICE_LABEL: &str = "Пополнение";

/// Number of stars for `amount`, rounded up. `rate_minor` must be positive.
pub fn stars_for(amount: Money, rate_minor: i64) -> i64 {
    assert!(rate_minor > 0, "stars_rate_minor must be positive");
    let a = amount.minor().max(0);
    (a + rate_minor - 1) / rate_minor
}

/// `provider_amount` stored with the payment: `120 XTR`.
pub fn provider_amount(stars: i64) -> String {
    format!("{stars} {CURRENCY}")
}

/// Stars back from a stored `provider_amount`.
pub fn parse_provider_amount(s: &str) -> Option<i64> {
    s.strip_suffix(CURRENCY)?.trim().parse().ok()
}

/// `sendInvoice` / `createInvoiceLink` parameters for a top-up:
/// title «Пополнение баланса», description «Nyqorix VPN: +300 ₽ на
/// баланс», payload = payment id.
pub fn invoice_params(payment_id: &str, amount: Money, stars: i64, brand: &str) -> InvoiceParams {
    InvoiceParams {
        title: INVOICE_TITLE.into(),
        description: format!("{brand}: +{amount} на баланс"),
        payload: payment_id.into(),
        provider_token: String::new(),
        currency: CURRENCY.into(),
        prices: vec![LabeledPrice {
            label: PRICE_LABEL.into(),
            amount: stars,
        }],
    }
}

/// The amount Telegram reports (`pre_checkout_query`, `successful_payment`)
/// matches the invoice.
pub fn amount_matches(expected_stars: i64, currency: &str, total_amount: i64) -> bool {
    currency == CURRENCY && total_amount == expected_stars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stars_round_up() {
        // Default rate 150 (1 ⭐ = 1,50 ₽).
        assert_eq!(stars_for(Money::rubles(300), 150), 200);
        assert_eq!(stars_for(Money::rubles(100), 150), 67); // 66.67 → 67
        assert_eq!(stars_for(Money::rubles(50), 150), 34); // 33.3 → 34
        assert_eq!(stars_for(Money::rubles(1000), 150), 667);
        assert_eq!(stars_for(Money::from_minor(150), 150), 1);
        assert_eq!(stars_for(Money::from_minor(151), 150), 2);
        assert_eq!(stars_for(Money::from_minor(1), 150), 1);
        assert_eq!(stars_for(Money::ZERO, 150), 0);
        assert_eq!(stars_for(Money::rubles(300), 100), 300);
    }

    #[test]
    fn invoice_shape() {
        let p = invoice_params("pay-1", Money::rubles(300), 200, "Nyqorix VPN");
        assert_eq!(p.title, "Пополнение баланса");
        assert_eq!(p.description, "Nyqorix VPN: +300\u{a0}₽ на баланс");
        assert_eq!(p.payload, "pay-1");
        assert_eq!(p.currency, "XTR");
        assert_eq!(p.provider_token, "");
        assert_eq!(
            p.prices,
            vec![LabeledPrice {
                label: "Пополнение".into(),
                amount: 200
            }]
        );
        assert_eq!(provider_amount(200), "200 XTR");
        assert_eq!(parse_provider_amount("200 XTR"), Some(200));
        assert_eq!(parse_provider_amount("2.10 USDT"), None);
        assert!(amount_matches(200, "XTR", 200));
        assert!(!amount_matches(200, "XTR", 199));
        assert!(!amount_matches(200, "USD", 200));
    }
}

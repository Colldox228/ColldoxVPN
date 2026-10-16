//! `/cabinet/topup`: amount and method → 303 to the payment link
//! (Telegram Stars: `createInvoiceLink`; CryptoBot: the invoice `pay_url`).
//! The balance is credited when the provider reports the payment (the bot
//! receives `successful_payment`; CryptoBot calls `/pay/cryptobot`).

use askama::Template;
use axum::extract::{Query, State};
use axum::response::Response;
use nyqorix_portal_core::domain::Provider;
use nyqorix_portal_core::payments::stars;
use nyqorix_portal_core::{AppState, Money, PortalError};
use serde::Deserialize;

use crate::ctx::{Ctx, FlashKind, Lk, LkForm};
use crate::render::{page, redirect, redirect_error, redirect_flash};

pub(crate) struct AmountVm {
    /// Value of the radio button (rubles, as typed by users).
    pub value: String,
    pub label: String,
    pub stars: i64,
    pub checked: bool,
}

#[derive(Template)]
#[template(path = "lk/topup.html")]
struct TopupTpl<'a> {
    ctx: &'a Ctx,
    balance: String,
    amounts: Vec<AmountVm>,
    custom: String,
    stars: bool,
    cryptobot: bool,
    rate: String,
    min: String,
    max: String,
    assets: String,
}

#[derive(Deserialize)]
pub(crate) struct TopupQuery {
    /// Suggested amount in minor units (from «не хватает …»).
    amount: Option<i64>,
}

fn rubles_value(m: Money) -> String {
    m.to_decimal_string().trim_end_matches(".00").to_string()
}

/// `GET /cabinet/topup[?amount=<minor>]`
pub(crate) async fn show(
    State(app): State<AppState>,
    Lk(ctx): Lk,
    Query(q): Query<TopupQuery>,
) -> Response {
    let s = &ctx.settings;
    let presets = s.topup_amounts();
    let wanted = q
        .amount
        .map(Money::from_minor)
        .filter(|m| *m >= s.topup_min() && *m <= s.topup_max());
    let preset_hit = wanted.is_some_and(|w| presets.contains(&w));
    let amounts: Vec<AmountVm> = presets
        .iter()
        .enumerate()
        .map(|(i, &m)| AmountVm {
            value: rubles_value(m),
            label: m.to_string(),
            stars: stars::stars_for(m, s.stars_rate_minor),
            checked: match wanted {
                Some(w) => w == m,
                None => i == 1.min(presets.len().saturating_sub(1)),
            },
        })
        .collect();
    let custom = match wanted {
        Some(w) if !preset_hit => rubles_value(w),
        _ => String::new(),
    };
    let cfg = &app.config.payments;
    let balance = app
        .portal
        .user_by_id(ctx.user().id)
        .await
        .map(|u| u.balance)
        .unwrap_or(ctx.user().balance);
    let tpl = TopupTpl {
        ctx: &ctx,
        balance: balance.to_string(),
        amounts,
        custom,
        stars: cfg.stars.enabled,
        cryptobot: cfg.cryptobot.enabled && app.cryptobot.is_some(),
        rate: Money::from_minor(s.stars_rate_minor).to_string(),
        min: s.topup_min().to_string(),
        max: s.topup_max().to_string(),
        assets: cfg.cryptobot.assets.join(", "),
    };
    page(&ctx, &tpl)
}

#[derive(Deserialize)]
pub(crate) struct TopupForm {
    #[serde(default)]
    amount: String,
    #[serde(default)]
    custom: String,
    #[serde(default)]
    method: String,
}

/// `POST /cabinet/topup` (amount | custom, method = stars | cryptobot)
pub(crate) async fn submit(
    State(app): State<AppState>,
    LkForm(ctx, f): LkForm<TopupForm>,
) -> Response {
    let back = "/cabinet/topup";
    let typed = if f.custom.trim().is_empty() {
        f.amount.trim()
    } else {
        f.custom.trim()
    };
    let amount = match Money::parse_user(typed) {
        Ok(m) if m.is_positive() => m,
        _ => {
            return redirect_flash(
                &ctx,
                back,
                FlashKind::Err,
                "Укажите сумму пополнения числом, например 300.",
            )
        }
    };
    let Some(provider) = Provider::parse(&f.method).filter(|p| *p != Provider::Manual) else {
        return redirect_flash(&ctx, back, FlashKind::Err, "Выберите способ оплаты.");
    };
    let portal = &app.portal;
    let payment = match portal.create_topup(ctx.user().id, amount, provider).await {
        Ok(p) => p,
        Err(e) => return redirect_error(&ctx, back, &e),
    };
    match provider {
        Provider::Stars => {
            let params = match portal.stars_invoice(&payment).await {
                Ok(p) => p,
                Err(e) => return redirect_error(&ctx, back, &e),
            };
            match app.telegram.create_invoice_link(&params).await {
                Ok(link) if link.starts_with("https://") => {
                    tracing::info!(payment = %payment.id, "Stars invoice link created");
                    redirect(&link)
                }
                Ok(_) => redirect_error(&ctx, back, &PortalError::PaymentProviderUnavailable),
                Err(e) => {
                    tracing::warn!(payment = %payment.id, error = %e, code = "payment_provider_unavailable", "createInvoiceLink failed");
                    redirect_error(&ctx, back, &PortalError::PaymentProviderUnavailable)
                }
            }
        }
        _ => match payment.pay_url.as_deref() {
            Some(u) if u.starts_with("https://") => redirect(u),
            _ => redirect_error(&ctx, back, &PortalError::PaymentProviderUnavailable),
        },
    }
}

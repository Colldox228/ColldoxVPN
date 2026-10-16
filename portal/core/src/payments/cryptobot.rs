//! CryptoBot (Crypto Pay API, <https://help.crypt.bot/crypto-pay-api>).
//!
//! * `createInvoice` with `currency_type = fiat` (the price is in rubles,
//!   the payer chooses one of `accepted_assets`), `payload` = payment id,
//!   `expires_in` = 3600; the payer opens `bot_invoice_url`.
//! * Webhook: header `crypto-pay-api-signature` =
//!   `hex(HMAC-SHA256(key = SHA-256(token), message = raw body))`, compared
//!   in constant time; `update_type = invoice_paid`.
//! * Without a webhook the scheduler polls `getInvoices`.

use std::sync::Arc;
use std::time::Duration;

use hyper::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

use crate::httpc::HttpClient;
use crate::money::Money;
use crate::util::{sha256, SecretString};

/// Invoice lifetime, seconds.
pub const INVOICE_TTL_S: u32 = 3600;
/// Header with the webhook signature.
pub const SIGNATURE_HEADER: &str = "crypto-pay-api-signature";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoBotError {
    #[error("CryptoBot unreachable: {0}")]
    Http(String),
    #[error("CryptoBot API error {code}: {name}")]
    Api { code: i64, name: String },
    #[error("unexpected CryptoBot response: {0}")]
    Decode(String),
}

/// `createInvoice` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateInvoice {
    pub amount: Money,
    /// Fiat currency code (`RUB`).
    pub fiat: String,
    pub accepted_assets: Vec<String>,
    /// The payment id.
    pub payload: String,
    pub description: String,
    pub expires_in: u32,
}

/// An invoice as returned by the API (fields the portal uses).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invoice {
    pub invoice_id: i64,
    #[serde(default)]
    pub hash: String,
    /// `active`, `paid` or `expired`.
    pub status: String,
    /// `crypto` or `fiat`.
    #[serde(default)]
    pub currency_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fiat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    /// Amount in `fiat` (or `asset`), decimal string.
    pub amount: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_amount: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_invoice_url: Option<String>,
    /// Older name of `bot_invoice_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<String>,
}

impl Invoice {
    /// The link the payer opens.
    pub fn url(&self) -> Option<&str> {
        self.bot_invoice_url.as_deref().or(self.pay_url.as_deref())
    }

    pub fn is_paid(&self) -> bool {
        self.status == "paid"
    }

    pub fn is_expired(&self) -> bool {
        self.status == "expired"
    }

    /// `2.10 USDT` once paid, otherwise `300.00 RUB`.
    pub fn provider_amount(&self) -> String {
        match (&self.paid_amount, &self.paid_asset) {
            (Some(a), Some(s)) => format!("{a} {s}"),
            _ => format!(
                "{} {}",
                self.amount,
                self.fiat.as_deref().or(self.asset.as_deref()).unwrap_or("")
            )
            .trim()
            .to_string(),
        }
    }
}

/// Webhook body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookUpdate {
    pub update_id: i64,
    pub update_type: String,
    #[serde(default)]
    pub request_date: String,
    pub payload: Invoice,
}

/// Crypto Pay API client. Cheap to clone.
#[derive(Clone)]
pub struct CryptoBot {
    http: HttpClient,
    base: Arc<str>,
    token: Arc<SecretString>,
    /// SHA-256(token): the webhook HMAC key.
    webhook_key: Arc<[u8; 32]>,
}

impl std::fmt::Debug for CryptoBot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CryptoBot")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct ApiError {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct ApiResponse {
    ok: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct InvoiceList {
    #[serde(default)]
    items: Vec<Invoice>,
}

impl CryptoBot {
    pub fn new(api_base: &str, token: SecretString, http: HttpClient) -> Self {
        let webhook_key = sha256(token.expose().as_bytes());
        Self {
            http,
            base: api_base.trim_end_matches('/').into(),
            token: Arc::new(token),
            webhook_key: Arc::new(webhook_key),
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, CryptoBotError> {
        let resp = self
            .http
            .send(
                Method::POST,
                &format!("{}/{}", self.base, method),
                &[
                    ("crypto-pay-api-token", self.token.expose()),
                    ("content-type", "application/json"),
                ],
                params.to_string().into(),
                Duration::from_secs(30),
            )
            .await
            .map_err(|e| CryptoBotError::Http(e.to_string()))?;
        let parsed: ApiResponse = serde_json::from_slice(&resp.body).map_err(|_| {
            CryptoBotError::Decode(format!("{method}: HTTP {} without API JSON", resp.status))
        })?;
        if parsed.ok {
            return Ok(parsed.result.unwrap_or(Value::Null));
        }
        let e = parsed.error.unwrap_or(ApiError {
            code: resp.status.as_u16() as i64,
            name: "UNKNOWN".into(),
        });
        Err(CryptoBotError::Api {
            code: e.code,
            name: e.name,
        })
    }

    /// `getMe` — checks the token.
    pub async fn get_me(&self) -> Result<Value, CryptoBotError> {
        self.call("getMe", json!({})).await
    }

    pub async fn create_invoice(&self, req: &CreateInvoice) -> Result<Invoice, CryptoBotError> {
        let v = self
            .call(
                "createInvoice",
                json!({
                    "currency_type": "fiat",
                    "fiat": req.fiat,
                    "amount": req.amount.to_decimal_string(),
                    "accepted_assets": req.accepted_assets.join(","),
                    "payload": req.payload,
                    "description": req.description,
                    "expires_in": req.expires_in,
                    "allow_comments": false,
                }),
            )
            .await?;
        serde_json::from_value(v).map_err(|e| CryptoBotError::Decode(format!("createInvoice: {e}")))
    }

    /// Invoices by id (at most 1000 per call).
    pub async fn get_invoices(&self, invoice_ids: &[i64]) -> Result<Vec<Invoice>, CryptoBotError> {
        if invoice_ids.is_empty() {
            return Ok(vec![]);
        }
        let ids: Vec<String> = invoice_ids.iter().take(1000).map(i64::to_string).collect();
        let v = self
            .call(
                "getInvoices",
                json!({ "invoice_ids": ids.join(","), "count": ids.len() }),
            )
            .await?;
        let list: InvoiceList = serde_json::from_value(v)
            .map_err(|e| CryptoBotError::Decode(format!("getInvoices: {e}")))?;
        Ok(list.items)
    }

    /// Checks the webhook signature of a raw body (constant time).
    pub fn verify_webhook(&self, body: &[u8], signature_hex: &str) -> bool {
        verify_with_key(&self.webhook_key, body, signature_hex)
    }

    /// Parses a webhook body (after [`CryptoBot::verify_webhook`]).
    pub fn parse_webhook(body: &[u8]) -> Result<WebhookUpdate, CryptoBotError> {
        serde_json::from_slice(body).map_err(|e| CryptoBotError::Decode(format!("webhook: {e}")))
    }
}

/// `hex(HMAC-SHA256(key = SHA-256(token), body))`.
pub fn signature(token: &str, body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &sha256(token.as_bytes()));
    hex::encode(ring::hmac::sign(&key, body).as_ref())
}

/// Constant-time check of a webhook signature against a token.
pub fn verify_signature(token: &str, body: &[u8], signature_hex: &str) -> bool {
    verify_with_key(&sha256(token.as_bytes()), body, signature_hex)
}

fn verify_with_key(key: &[u8; 32], body: &[u8], signature_hex: &str) -> bool {
    let Ok(given) = hex::decode(signature_hex.trim()) else {
        return false;
    };
    if given.len() != 32 {
        return false;
    }
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    let expected = ring::hmac::sign(&k, body);
    bool::from(expected.as_ref().ct_eq(&given))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::MockCryptoBot;

    const TOKEN: &str = "1234:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const BODY: &[u8] = br#"{"update_id":1,"update_type":"invoice_paid"}"#;
    // Python: hmac.new(sha256(TOKEN).digest(), BODY, sha256).hexdigest()
    const SIG: &str = "955ee93fd2f7111472073cddaca82586fdb12b64b47bc1c24e62de45c7a80dce";

    #[test]
    fn webhook_signature() {
        assert_eq!(signature(TOKEN, BODY), SIG);
        assert!(verify_signature(TOKEN, BODY, SIG));
        assert!(
            verify_signature(TOKEN, BODY, &SIG.to_uppercase()),
            "hex case-insensitive"
        );
        let mut tampered = BODY.to_vec();
        tampered[5] ^= 1;
        assert!(!verify_signature(TOKEN, &tampered, SIG));
        assert!(!verify_signature("1234:other", BODY, SIG));
        assert!(!verify_signature(TOKEN, BODY, &SIG[..62]));
        assert!(!verify_signature(TOKEN, BODY, "zz"));
        assert!(!verify_signature(TOKEN, BODY, ""));
        let cb = CryptoBot::new(
            "http://127.0.0.1:9",
            SecretString::new(TOKEN),
            HttpClient::new(),
        );
        assert!(cb.verify_webhook(BODY, SIG));
        assert!(!cb.verify_webhook(BODY, &"0".repeat(64)));
        assert!(!format!("{cb:?}").contains("AAAA"));
    }

    #[test]
    fn invoice_amounts() {
        let mut inv: Invoice = serde_json::from_value(json!({
            "invoice_id": 7, "hash": "IV7", "status": "active", "currency_type": "fiat",
            "fiat": "RUB", "amount": "300", "bot_invoice_url": "https://t.me/CryptoBot?start=IV7",
            "payload": "pay-1", "created_at": "2026-10-12T10:00:00.000Z"
        }))
        .unwrap();
        assert_eq!(inv.url(), Some("https://t.me/CryptoBot?start=IV7"));
        assert_eq!(inv.provider_amount(), "300 RUB");
        inv.paid_asset = Some("USDT".into());
        inv.paid_amount = Some("3.21".into());
        inv.status = "paid".into();
        assert!(inv.is_paid());
        assert_eq!(inv.provider_amount(), "3.21 USDT");
        let wh = CryptoBot::parse_webhook(
            json!({"update_id": 9, "update_type": "invoice_paid", "request_date": "2026-10-12T10:05:00.000Z", "payload": inv})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(wh.payload.invoice_id, 7);
        assert!(CryptoBot::parse_webhook(b"{}").is_err());
    }

    #[tokio::test]
    async fn client_against_mock() {
        let mock = MockCryptoBot::start(TOKEN).await;
        let cb = CryptoBot::new(
            &mock.api_base(),
            SecretString::new(TOKEN),
            HttpClient::new(),
        );
        cb.get_me().await.unwrap();
        let inv = cb
            .create_invoice(&CreateInvoice {
                amount: Money::rubles(300),
                fiat: "RUB".into(),
                accepted_assets: vec!["USDT".into(), "TON".into()],
                payload: "pay-1".into(),
                description: "Nyqorix VPN: +300 ₽".into(),
                expires_in: INVOICE_TTL_S,
            })
            .await
            .unwrap();
        assert_eq!(inv.status, "active");
        assert!(inv.url().unwrap().starts_with("https://"));
        let req = mock.last_create().unwrap();
        assert_eq!(req["currency_type"], "fiat");
        assert_eq!(req["fiat"], "RUB");
        assert_eq!(req["amount"], "300.00");
        assert_eq!(req["accepted_assets"], "USDT,TON");
        assert_eq!(req["payload"], "pay-1");
        assert_eq!(req["expires_in"], 3600);

        mock.mark_paid(inv.invoice_id, "USDT", "3.21");
        let got = cb.get_invoices(&[inv.invoice_id, 999]).await.unwrap();
        assert_eq!(got.len(), 1);
        assert!(got[0].is_paid());
        assert_eq!(got[0].payload.as_deref(), Some("pay-1"));
        assert!(cb.get_invoices(&[]).await.unwrap().is_empty());

        let bad = CryptoBot::new(
            &mock.api_base(),
            SecretString::new("1:bad"),
            HttpClient::new(),
        );
        assert_eq!(
            bad.get_me().await.unwrap_err(),
            CryptoBotError::Api {
                code: 401,
                name: "UNAUTHORIZED".into()
            }
        );
    }
}

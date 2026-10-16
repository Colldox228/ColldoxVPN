//! [`MockCryptoBot`]: an in-process imitation of the Crypto Pay API
//! (`getMe`, `createInvoice`, `getInvoices`) and of its webhook.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use crate::money::Money;
use crate::payments::cryptobot::{signature, Invoice, SIGNATURE_HEADER};

/// Token [`MockCryptoBot::start`] is usually given.
pub const MOCK_CRYPTOBOT_TOKEN: &str = "12345:AAMockCryptoPayTokenForTests";

#[derive(Debug)]
struct CbState {
    token: String,
    next_invoice: i64,
    next_update: i64,
    invoices: Vec<Value>,
    calls: Vec<(String, Value)>,
    failures: HashMap<String, VecDeque<(u16, String)>>,
}

struct ServerGuard(JoinHandle<()>);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The mock Crypto Pay API. Cheap to clone; stops with the last clone.
#[derive(Clone)]
pub struct MockCryptoBot {
    addr: SocketAddr,
    state: Arc<Mutex<CbState>>,
    _server: Arc<ServerGuard>,
}

impl std::fmt::Debug for MockCryptoBot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockCryptoBot")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

fn lock(s: &Mutex<CbState>) -> MutexGuard<'_, CbState> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

fn iso_now() -> String {
    let t = crate::util::unix_now();
    let (y, m, d) = crate::util::civil_from_days(t.div_euclid(crate::util::DAY));
    let s = t.rem_euclid(crate::util::DAY);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

fn ok(result: Value) -> Response {
    Json(json!({ "ok": true, "result": result })).into_response()
}

fn err(code: u16, name: &str) -> Response {
    (
        StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
        Json(json!({ "ok": false, "error": { "code": code, "name": name } })),
    )
        .into_response()
}

impl MockCryptoBot {
    pub async fn start(token: &str) -> Self {
        let state = Arc::new(Mutex::new(CbState {
            token: token.to_string(),
            next_invoice: 1,
            next_update: 1,
            invoices: vec![],
            calls: vec![],
            failures: HashMap::new(),
        }));
        let app = Router::new()
            .route("/api/{method}", any(handle))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            addr,
            state,
            _server: Arc::new(ServerGuard(task)),
        }
    }

    /// Value for `payments.cryptobot.api_base`.
    pub fn api_base(&self) -> String {
        format!("http://{}/api", self.addr)
    }

    pub fn token(&self) -> String {
        lock(&self.state).token.clone()
    }

    /// Parameters of the latest `createInvoice`.
    pub fn last_create(&self) -> Option<Value> {
        lock(&self.state)
            .calls
            .iter()
            .rev()
            .find(|(m, _)| m == "createInvoice")
            .map(|(_, p)| p.clone())
    }

    /// Every call: `(method, parameters)`.
    pub fn calls(&self) -> Vec<(String, Value)> {
        lock(&self.state).calls.clone()
    }

    pub fn call_count(&self, method: &str) -> usize {
        lock(&self.state)
            .calls
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }

    pub fn invoice(&self, invoice_id: i64) -> Option<Invoice> {
        lock(&self.state)
            .invoices
            .iter()
            .find(|i| i["invoice_id"] == invoice_id)
            .and_then(|i| serde_json::from_value(i.clone()).ok())
    }

    /// The payer paid in `asset` (e.g. `USDT`, `3.21`).
    pub fn mark_paid(&self, invoice_id: i64, asset: &str, paid_amount: &str) {
        let mut st = lock(&self.state);
        if let Some(i) = st
            .invoices
            .iter_mut()
            .find(|i| i["invoice_id"] == invoice_id)
        {
            i["status"] = json!("paid");
            i["paid_asset"] = json!(asset);
            i["paid_amount"] = json!(paid_amount);
            i["paid_at"] = json!(iso_now());
        }
    }

    pub fn mark_expired(&self, invoice_id: i64) {
        let mut st = lock(&self.state);
        if let Some(i) = st
            .invoices
            .iter_mut()
            .find(|i| i["invoice_id"] == invoice_id)
        {
            i["status"] = json!("expired");
        }
    }

    /// The next call of `method` fails with `{"code": code, "name": name}`.
    pub fn fail_next(&self, method: &str, code: u16, name: &str) {
        lock(&self.state)
            .failures
            .entry(method.into())
            .or_default()
            .push_back((code, name.into()));
    }

    /// An `invoice_paid` webhook body for the invoice (as it is now) and
    /// its `crypto-pay-api-signature`. Header name: [`SIGNATURE_HEADER`].
    pub fn webhook_paid(&self, invoice_id: i64) -> (Vec<u8>, String) {
        let mut st = lock(&self.state);
        let inv = st
            .invoices
            .iter()
            .find(|i| i["invoice_id"] == invoice_id)
            .cloned()
            .unwrap_or(Value::Null);
        let id = st.next_update;
        st.next_update += 1;
        let body = json!({
            "update_id": id,
            "update_type": "invoice_paid",
            "request_date": iso_now(),
            "payload": inv,
        })
        .to_string()
        .into_bytes();
        let sig = signature(&st.token, &body);
        (body, sig)
    }

    pub fn signature_header() -> &'static str {
        SIGNATURE_HEADER
    }
}

/// Parameters from the JSON body or the query string.
fn params(body: &[u8], query: Option<&str>) -> Value {
    if let Ok(v @ Value::Object(_)) = serde_json::from_slice::<Value>(body) {
        return v;
    }
    let mut m = serde_json::Map::new();
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        m.insert(k.to_string(), Value::String(v.to_string()));
    }
    Value::Object(m)
}

fn str_param(p: &Value, key: &str) -> Option<String> {
    match p.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

async fn handle(
    State(state): State<Arc<Mutex<CbState>>>,
    Path(method): Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = params(&body, uri.query());
    let mut st = lock(&state);
    st.calls.push((method.clone(), p.clone()));
    let token = headers
        .get("crypto-pay-api-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if token != st.token {
        return err(401, "UNAUTHORIZED");
    }
    if let Some((code, name)) = st.failures.get_mut(&method).and_then(VecDeque::pop_front) {
        return err(code, &name);
    }
    match method.as_str() {
        "getMe" => ok(
            json!({ "app_id": 1, "name": "Nyqorix test app", "payment_processing_bot_username": "CryptoTestnetBot" }),
        ),
        "createInvoice" => {
            let currency_type = str_param(&p, "currency_type").unwrap_or_else(|| "crypto".into());
            let Some(amount) = str_param(&p, "amount") else {
                return err(400, "AMOUNT_REQUIRED");
            };
            match Money::parse_decimal(&amount) {
                Some(m) if m.is_positive() => {}
                _ => return err(400, "AMOUNT_INVALID"),
            }
            let fiat = str_param(&p, "fiat");
            let asset = str_param(&p, "asset");
            if currency_type == "fiat" && fiat.is_none() {
                return err(400, "FIAT_REQUIRED");
            }
            if currency_type == "crypto" && asset.is_none() {
                return err(400, "ASSET_REQUIRED");
            }
            if str_param(&p, "payload").is_some_and(|s| s.len() > 4096) {
                return err(400, "PAYLOAD_TOO_LONG");
            }
            let id = st.next_invoice;
            st.next_invoice += 1;
            let hash = format!("IVmock{id}");
            let mut inv = json!({
                "invoice_id": id,
                "hash": hash,
                "currency_type": currency_type,
                "amount": amount,
                "bot_invoice_url": format!("https://t.me/CryptoTestnetBot?start={hash}"),
                "mini_app_invoice_url": format!("https://t.me/CryptoTestnetBot/app?startapp=invoice-{hash}"),
                "web_app_invoice_url": format!("https://testnet-app.send.tg/invoices/{hash}"),
                "status": "active",
                "created_at": iso_now(),
                "allow_comments": false,
                "allow_anonymous": true,
            });
            for k in [
                "fiat",
                "asset",
                "accepted_assets",
                "payload",
                "description",
                "expires_in",
            ] {
                if let Some(v) = p.get(k) {
                    inv[k] = v.clone();
                }
            }
            st.invoices.push(inv.clone());
            ok(inv)
        }
        "getInvoices" => {
            let ids: Option<Vec<i64>> = str_param(&p, "invoice_ids")
                .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect());
            let status = str_param(&p, "status");
            let count = str_param(&p, "count")
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(100)
                .clamp(1, 1000);
            let items: Vec<Value> = st
                .invoices
                .iter()
                .filter(|i| {
                    ids.as_ref().is_none_or(|ids| {
                        i["invoice_id"].as_i64().is_some_and(|x| ids.contains(&x))
                    })
                })
                .filter(|i| status.as_ref().is_none_or(|s| i["status"] == s.as_str()))
                .take(count)
                .cloned()
                .collect();
            ok(json!({ "items": items }))
        }
        _ => err(405, "METHOD_NOT_FOUND"),
    }
}

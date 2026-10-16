//! [`MockTelegram`]: an in-process imitation of the Telegram Bot API.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Map, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{MOCK_BOT_ID, MOCK_BOT_TOKEN, MOCK_BOT_USERNAME};
use crate::httpc::{HttpClient, HttpError};
use crate::telegram::{InvoiceParams, User};

/// Largest request the mock accepts (APK uploads in tests are small).
const MAX_BODY: usize = 64 * 1024 * 1024;
/// Calls kept in memory (long polling records one call per poll).
const MAX_CALLS: usize = 20_000;

/// A file uploaded with multipart (`sendPhoto`, `sendDocument`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedFile {
    pub field: String,
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// One recorded Bot API call.
#[derive(Debug, Clone, PartialEq)]
pub struct TgCall {
    pub method: String,
    /// JSON body as sent, or the multipart text fields as JSON strings.
    pub params: Value,
    pub files: Vec<RecordedFile>,
    /// The mock answered `ok: true`.
    pub ok: bool,
}

impl TgCall {
    /// `chat_id` (number or string, as JSON or multipart send it).
    pub fn chat_id(&self) -> Option<i64> {
        param_i64(&self.params, "chat_id")
    }

    /// `text` of `sendMessage` / `editMessageText`, or `caption`.
    pub fn text(&self) -> Option<&str> {
        self.params
            .get("text")
            .or_else(|| self.params.get("caption"))
            .and_then(Value::as_str)
    }

    /// `callback_data` of every inline button (multipart sends the markup
    /// as a JSON string; both forms are understood).
    pub fn button_data(&self) -> Vec<String> {
        self.buttons()
            .into_iter()
            .filter_map(|b| {
                b.get("callback_data")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    /// Every inline button as JSON (`text`, `callback_data`, `url`, …).
    pub fn buttons(&self) -> Vec<Value> {
        let markup = match self.params.get("reply_markup") {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
            Some(v) => v.clone(),
            None => Value::Null,
        };
        markup
            .get("inline_keyboard")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(Value::as_array)
                    .flatten()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A Stars payment started with [`MockTelegram::pay_invoice`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulatedPayment {
    /// Id of the `pre_checkout_query` update.
    pub query_id: String,
    /// `telegram_payment_charge_id` the `successful_payment` will carry.
    pub charge_id: String,
}

#[derive(Debug, Clone)]
struct Failure {
    code: u16,
    description: String,
    retry_after: Option<u64>,
}

#[derive(Debug, Clone)]
struct PendingPayment {
    user: User,
    payload: String,
    currency: String,
    total_amount: i64,
    charge_id: String,
}

#[derive(Debug, Default)]
struct WebhookState {
    url: String,
    secret_token: Option<String>,
    allowed_updates: Vec<String>,
}

#[derive(Debug)]
struct MockState {
    token: String,
    next_update_id: i64,
    next_message_id: i64,
    next_id: u64,
    updates: VecDeque<Value>,
    calls: Vec<TgCall>,
    failures: HashMap<String, VecDeque<Failure>>,
    blocked: HashSet<i64>,
    webhook: Option<WebhookState>,
    commands: Value,
    pending_payments: HashMap<String, PendingPayment>,
}

struct Shared {
    state: Mutex<MockState>,
    /// Bumped on every injected update (wakes long polls).
    updates_tx: watch::Sender<u64>,
    /// Bumped on every recorded call.
    calls_tx: watch::Sender<u64>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, MockState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

struct ServerGuard(JoinHandle<()>);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The mock Bot API server. Cheap to clone; the server stops when the last
/// clone is dropped.
#[derive(Clone)]
pub struct MockTelegram {
    addr: SocketAddr,
    shared: Arc<Shared>,
    _server: Arc<ServerGuard>,
}

impl std::fmt::Debug for MockTelegram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockTelegram")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

fn now() -> i64 {
    crate::util::unix_now()
}

fn param_i64(p: &Value, key: &str) -> Option<i64> {
    match p.get(key)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn param_str<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str)
}

fn param_bool(p: &Value, key: &str) -> Option<bool> {
    match p.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// A JSON parameter that multipart sends as a string.
fn param_json(p: &Value, key: &str) -> Value {
    match p.get(key) {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::String(s.clone())),
        Some(v) => v.clone(),
        None => Value::Null,
    }
}

fn chat_json(id: i64) -> Value {
    if id > 0 {
        json!({ "id": id, "type": "private" })
    } else {
        json!({ "id": id, "type": "supergroup", "title": "Group" })
    }
}

fn user_json(u: &User) -> Value {
    serde_json::to_value(u).expect("user serialises")
}

fn bot_user() -> User {
    User {
        id: MOCK_BOT_ID,
        is_bot: true,
        first_name: "Nyqorix VPN".into(),
        last_name: None,
        username: Some(MOCK_BOT_USERNAME.into()),
        language_code: None,
    }
}

/// `message` update with `text` from `user` in their private chat (no
/// `update_id`: [`MockTelegram::push_update`] assigns one).
pub fn text_update(user: &User, message_id: i64, text: &str) -> Value {
    let mut msg = json!({
        "message_id": message_id,
        "from": user_json(user),
        "chat": chat_json(user.id),
        "date": now(),
        "text": text,
    });
    if let Some(cmd_len) = text
        .starts_with('/')
        .then(|| text.split_whitespace().next().map(str::len))
        .flatten()
    {
        msg["entities"] = json!([{ "type": "bot_command", "offset": 0, "length": cmd_len }]);
    }
    json!({ "message": msg })
}

/// `callback_query` update: `user` pressed a button with `data` under the
/// bot message `message_id`.
pub fn callback_update(user: &User, query_id: &str, data: &str, message_id: i64) -> Value {
    json!({
        "callback_query": {
            "id": query_id,
            "from": user_json(user),
            "message": {
                "message_id": message_id,
                "from": user_json(&bot_user()),
                "chat": chat_json(user.id),
                "date": now(),
                "text": "…",
            },
            "chat_instance": format!("ci{}", user.id),
            "data": data,
        }
    })
}

/// `pre_checkout_query` update.
pub fn pre_checkout_update(
    user: &User,
    query_id: &str,
    payload: &str,
    currency: &str,
    total_amount: i64,
) -> Value {
    json!({
        "pre_checkout_query": {
            "id": query_id,
            "from": user_json(user),
            "currency": currency,
            "total_amount": total_amount,
            "invoice_payload": payload,
        }
    })
}

/// `message` update with `successful_payment`.
pub fn successful_payment_update(
    user: &User,
    message_id: i64,
    payload: &str,
    currency: &str,
    total_amount: i64,
    charge_id: &str,
) -> Value {
    json!({
        "message": {
            "message_id": message_id,
            "from": user_json(user),
            "chat": chat_json(user.id),
            "date": now(),
            "successful_payment": {
                "currency": currency,
                "total_amount": total_amount,
                "invoice_payload": payload,
                "telegram_payment_charge_id": charge_id,
                "provider_payment_charge_id": "",
            }
        }
    })
}

/// `my_chat_member` update: the user changed the bot's status in their
/// private chat (`kicked` = blocked the bot, `member` = unblocked).
pub fn chat_member_update(user: &User, new_status: &str) -> Value {
    let old = if new_status == "kicked" {
        "member"
    } else {
        "kicked"
    };
    json!({
        "my_chat_member": {
            "chat": chat_json(user.id),
            "from": user_json(user),
            "date": now(),
            "old_chat_member": { "status": old, "user": user_json(&bot_user()) },
            "new_chat_member": { "status": new_status, "user": user_json(&bot_user()) },
        }
    })
}

/// Posts an update to a webhook URL like Telegram does (JSON body,
/// `X-Telegram-Bot-Api-Secret-Token` when a secret is set). Returns the
/// HTTP status and body.
pub async fn post_update(
    url: &str,
    secret_token: Option<&str>,
    update: &Value,
) -> Result<(u16, Bytes), HttpError> {
    let mut headers = vec![];
    if let Some(s) = secret_token {
        headers.push(("x-telegram-bot-api-secret-token", s));
    }
    let r = HttpClient::new()
        .post_json(url, &headers, update, Duration::from_secs(30))
        .await?;
    Ok((r.status.as_u16(), r.body))
}

fn api_ok(result: Value) -> Response {
    Json(json!({ "ok": true, "result": result })).into_response()
}

fn api_err(code: u16, description: &str, retry_after: Option<u64>) -> Response {
    let mut body = json!({ "ok": false, "error_code": code, "description": description });
    if let Some(r) = retry_after {
        body["parameters"] = json!({ "retry_after": r });
    }
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
    (status, Json(body)).into_response()
}

impl MockTelegram {
    /// Starts the mock with [`MOCK_BOT_TOKEN`].
    pub async fn start() -> Self {
        Self::start_with_token(MOCK_BOT_TOKEN).await
    }

    pub async fn start_with_token(token: &str) -> Self {
        let (updates_tx, _) = watch::channel(0u64);
        let (calls_tx, _) = watch::channel(0u64);
        let shared = Arc::new(Shared {
            state: Mutex::new(MockState {
                token: token.to_string(),
                next_update_id: 1,
                next_message_id: 1,
                next_id: 1,
                updates: VecDeque::new(),
                calls: Vec::new(),
                failures: HashMap::new(),
                blocked: HashSet::new(),
                webhook: None,
                commands: json!([]),
                pending_payments: HashMap::new(),
            }),
            updates_tx,
            calls_tx,
        });
        let app = Router::new()
            .route("/{bot}/{method}", any(handle))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            addr,
            shared,
            _server: Arc::new(ServerGuard(task)),
        }
    }

    /// Value for `telegram.api_base`.
    pub fn api_base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The bot as `getMe` returns it.
    pub fn bot_user(&self) -> User {
        bot_user()
    }

    // ---- recorded calls -------------------------------------------------

    pub fn calls(&self) -> Vec<TgCall> {
        self.shared.lock().calls.clone()
    }

    pub fn calls_of(&self, method: &str) -> Vec<TgCall> {
        self.shared
            .lock()
            .calls
            .iter()
            .filter(|c| c.method == method)
            .cloned()
            .collect()
    }

    pub fn last_call(&self, method: &str) -> Option<TgCall> {
        self.shared
            .lock()
            .calls
            .iter()
            .rev()
            .find(|c| c.method == method)
            .cloned()
    }

    pub fn call_count(&self, method: &str) -> usize {
        self.shared
            .lock()
            .calls
            .iter()
            .filter(|c| c.method == method)
            .count()
    }

    /// Calls addressed to a chat (`sendMessage`, `sendPhoto`, …), in order.
    pub fn calls_to_chat(&self, chat_id: i64) -> Vec<TgCall> {
        self.shared
            .lock()
            .calls
            .iter()
            .filter(|c| c.chat_id() == Some(chat_id))
            .cloned()
            .collect()
    }

    /// Texts of successful `sendMessage` calls to a chat.
    pub fn sent_texts(&self, chat_id: i64) -> Vec<String> {
        self.calls_to_chat(chat_id)
            .into_iter()
            .filter(|c| c.method == "sendMessage" && c.ok)
            .filter_map(|c| c.text().map(str::to_string))
            .collect()
    }

    pub fn clear_calls(&self) {
        self.shared.lock().calls.clear();
    }

    /// Waits until at least `n` calls of `method` were recorded; returns
    /// them (empty after `timeout`).
    pub async fn wait_for_calls(&self, method: &str, n: usize, timeout: Duration) -> Vec<TgCall> {
        let mut rx = self.shared.calls_tx.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            rx.borrow_and_update();
            let v = self.calls_of(method);
            if v.len() >= n {
                return v;
            }
            if tokio::time::timeout_at(deadline, rx.changed())
                .await
                .is_err()
            {
                return vec![];
            }
        }
    }

    /// Waits for the next call of `method` after the ones already recorded.
    pub async fn wait_for_next(&self, method: &str, timeout: Duration) -> Option<TgCall> {
        let have = self.call_count(method);
        self.wait_for_calls(method, have + 1, timeout)
            .await
            .into_iter()
            .nth(have)
    }

    // ---- injected updates -----------------------------------------------

    /// Queues an update for `getUpdates`; assigns `update_id` when missing
    /// (an explicit id moves the counter past it). Returns the id.
    pub fn push_update(&self, mut update: Value) -> i64 {
        let id = {
            let mut st = self.shared.lock();
            let id = match update.get("update_id").and_then(Value::as_i64) {
                Some(id) => id,
                None => {
                    let id = st.next_update_id;
                    update["update_id"] = json!(id);
                    id
                }
            };
            st.next_update_id = st.next_update_id.max(id + 1);
            st.updates.push_back(update);
            id
        };
        self.shared.updates_tx.send_modify(|v| *v += 1);
        id
    }

    /// Queues an update exactly as given (even if malformed).
    pub fn push_raw_update(&self, update: Value) -> i64 {
        self.push_update(update)
    }

    fn next_message_id(&self) -> i64 {
        let mut st = self.shared.lock();
        let id = st.next_message_id;
        st.next_message_id += 1;
        id
    }

    fn next_id(&self, prefix: &str) -> String {
        let mut st = self.shared.lock();
        let id = st.next_id;
        st.next_id += 1;
        format!("{prefix}{id}")
    }

    /// The user sends `text` (a command or a reply). Returns the update id.
    pub fn push_text(&self, user: &User, text: &str) -> i64 {
        let mid = self.next_message_id();
        self.push_update(text_update(user, mid, text))
    }

    /// The user presses a button with `data` under bot message
    /// `message_id`. Returns the callback query id.
    pub fn push_callback(&self, user: &User, data: &str, message_id: i64) -> String {
        let qid = self.next_id("cbq");
        self.push_update(callback_update(user, &qid, data, message_id));
        qid
    }

    /// A `pre_checkout_query`. Returns its id.
    pub fn push_pre_checkout(
        &self,
        user: &User,
        payload: &str,
        currency: &str,
        total_amount: i64,
    ) -> String {
        let qid = self.next_id("pcq");
        self.push_update(pre_checkout_update(
            user,
            &qid,
            payload,
            currency,
            total_amount,
        ));
        qid
    }

    /// A `successful_payment` message (also for repeated deliveries).
    pub fn push_successful_payment(
        &self,
        user: &User,
        payload: &str,
        currency: &str,
        total_amount: i64,
        charge_id: &str,
    ) -> i64 {
        let mid = self.next_message_id();
        self.push_update(successful_payment_update(
            user,
            mid,
            payload,
            currency,
            total_amount,
            charge_id,
        ))
    }

    /// The user blocked (`kicked`) or unblocked (`member`) the bot.
    pub fn push_chat_member(&self, user: &User, new_status: &str) -> i64 {
        self.push_update(chat_member_update(user, new_status))
    }

    /// Updates waiting for `getUpdates`.
    pub fn pending_updates(&self) -> usize {
        self.shared.lock().updates.len()
    }

    // ---- payments -------------------------------------------------------

    /// Parameters of the latest `sendInvoice` or `createInvoiceLink`.
    pub fn last_invoice(&self) -> Option<InvoiceParams> {
        let st = self.shared.lock();
        st.calls
            .iter()
            .rev()
            .find(|c| c.ok && (c.method == "sendInvoice" || c.method == "createInvoiceLink"))
            .and_then(|c| serde_json::from_value(c.params.clone()).ok())
    }

    /// Simulates paying an invoice like Telegram: a `pre_checkout_query`
    /// is queued; when the bot answers it with `ok = true`, a
    /// `successful_payment` message follows automatically (`ok = false`
    /// ends the payment).
    pub fn pay_invoice(
        &self,
        user: &User,
        payload: &str,
        currency: &str,
        total_amount: i64,
    ) -> SimulatedPayment {
        let charge_id = self.next_id("stxMockCharge");
        let query_id = self.next_id("pcq");
        self.shared.lock().pending_payments.insert(
            query_id.clone(),
            PendingPayment {
                user: user.clone(),
                payload: payload.into(),
                currency: currency.into(),
                total_amount,
                charge_id: charge_id.clone(),
            },
        );
        self.push_update(pre_checkout_update(
            user,
            &query_id,
            payload,
            currency,
            total_amount,
        ));
        SimulatedPayment {
            query_id,
            charge_id,
        }
    }

    /// [`MockTelegram::pay_invoice`] for the latest invoice sent.
    pub fn pay_last_invoice(&self, user: &User) -> Option<SimulatedPayment> {
        let inv = self.last_invoice()?;
        let total: i64 = inv.prices.iter().map(|p| p.amount).sum();
        Some(self.pay_invoice(user, &inv.payload, &inv.currency, total))
    }

    // ---- failures -------------------------------------------------------

    /// The next call of `method` fails with this error (queued: several
    /// calls make several failures).
    pub fn fail_next(&self, method: &str, code: u16, description: &str, retry_after: Option<u64>) {
        self.shared
            .lock()
            .failures
            .entry(method.to_string())
            .or_default()
            .push_back(Failure {
                code,
                description: description.into(),
                retry_after,
            });
    }

    /// Every call to this chat gets 403 «bot was blocked by the user».
    pub fn block_chat(&self, chat_id: i64) {
        self.shared.lock().blocked.insert(chat_id);
    }

    pub fn unblock_chat(&self, chat_id: i64) {
        self.shared.lock().blocked.remove(&chat_id);
    }

    // ---- webhook --------------------------------------------------------

    /// `(url, secret_token)` registered with `setWebhook`.
    pub fn webhook(&self) -> Option<(String, Option<String>)> {
        self.shared
            .lock()
            .webhook
            .as_ref()
            .map(|w| (w.url.clone(), w.secret_token.clone()))
    }

    /// Delivers an update to the registered webhook like Telegram would.
    pub async fn deliver_webhook(&self, mut update: Value) -> Result<(u16, Bytes), String> {
        let (url, secret) = self.webhook().ok_or("no webhook is set")?;
        if update.get("update_id").is_none() {
            let mut st = self.shared.lock();
            update["update_id"] = json!(st.next_update_id);
            st.next_update_id += 1;
        }
        post_update(&url, secret.as_deref(), &update)
            .await
            .map_err(|e| e.to_string())
    }

    // ---- request handling ----------------------------------------------

    fn record(shared: &Shared, call: TgCall) {
        {
            let mut st = shared.lock();
            if st.calls.len() >= MAX_CALLS {
                st.calls.drain(..MAX_CALLS / 2);
            }
            st.calls.push(call);
        }
        shared.calls_tx.send_modify(|v| *v += 1);
    }
}

async fn parse_request(req: Request) -> Result<(Value, Vec<RecordedFile>), String> {
    let ct = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ct.starts_with("multipart/form-data") {
        let mut mp = Multipart::from_request(req, &())
            .await
            .map_err(|e| format!("multipart: {e}"))?;
        let mut params = Map::new();
        let mut files = vec![];
        while let Some(field) = mp
            .next_field()
            .await
            .map_err(|e| format!("multipart: {e}"))?
        {
            let name = field.name().unwrap_or("").to_string();
            let filename = field.file_name().map(str::to_string);
            let content_type = field.content_type().unwrap_or("").to_string();
            let data = field.bytes().await.map_err(|e| format!("multipart: {e}"))?;
            match filename {
                Some(filename) => files.push(RecordedFile {
                    field: name,
                    filename,
                    content_type,
                    data: data.to_vec(),
                }),
                None => {
                    params.insert(name, Value::String(String::from_utf8_lossy(&data).into()));
                }
            }
        }
        return Ok((Value::Object(params), files));
    }
    let body = Bytes::from_request(req, &())
        .await
        .map_err(|e| format!("body: {e}"))?;
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok((json!({}), vec![]));
    }
    let v: Value = serde_json::from_slice(&body).map_err(|e| format!("JSON: {e}"))?;
    if !v.is_object() {
        return Err("JSON body must be an object".into());
    }
    Ok((v, vec![]))
}

async fn handle(
    State(shared): State<Arc<Shared>>,
    Path((bot, method)): Path<(String, String)>,
    req: Request,
) -> Response {
    let (params, files) = match parse_request(req).await {
        Ok(p) => p,
        Err(e) => {
            MockTelegram::record(
                &shared,
                TgCall {
                    method: method.clone(),
                    params: Value::Null,
                    files: vec![],
                    ok: false,
                },
            );
            return api_err(400, &format!("Bad Request: {e}"), None);
        }
    };
    let token_ok = bot.strip_prefix("bot") == Some(shared.lock().token.as_str());
    let resp = if !token_ok {
        Err((401, "Unauthorized".to_string(), None))
    } else {
        dispatch(&shared, &method, &params, &files).await
    };
    let ok = resp.is_ok();
    MockTelegram::record(
        &shared,
        TgCall {
            method,
            params,
            files,
            ok,
        },
    );
    match resp {
        Ok(v) => api_ok(v),
        Err((code, d, retry)) => api_err(code, &d, retry),
    }
}

type Answer = Result<Value, (u16, String, Option<u64>)>;

fn bad(d: &str) -> Answer {
    Err((400, format!("Bad Request: {d}"), None))
}

fn message(st: &mut MockState, chat_id: i64, extra: Value) -> Value {
    let id = st.next_message_id;
    st.next_message_id += 1;
    let mut m = json!({
        "message_id": id,
        "from": user_json(&bot_user()),
        "chat": chat_json(chat_id),
        "date": now(),
    });
    if let (Value::Object(m), Value::Object(e)) = (&mut m, extra) {
        m.extend(e);
    }
    m
}

fn file_ids(st: &mut MockState, prefix: &str) -> (String, String) {
    let n = st.next_id;
    st.next_id += 1;
    (format!("{prefix}FileId{n}"), format!("{prefix}Unique{n}"))
}

async fn dispatch(shared: &Shared, method: &str, p: &Value, files: &[RecordedFile]) -> Answer {
    {
        let mut st = shared.lock();
        if let Some(f) = st.failures.get_mut(method).and_then(VecDeque::pop_front) {
            return Err((f.code, f.description, f.retry_after));
        }
        if let Some(chat) = param_i64(p, "chat_id") {
            if st.blocked.contains(&chat) {
                return Err((403, "Forbidden: bot was blocked by the user".into(), None));
            }
        }
    }
    let need_chat = || {
        param_i64(p, "chat_id").ok_or((400, "Bad Request: chat_id is required".to_string(), None))
    };
    match method {
        "getMe" => Ok(user_json(&bot_user())),
        "getUpdates" => get_updates(shared, p).await,
        "setWebhook" => {
            let url = param_str(p, "url").unwrap_or("").to_string();
            let mut st = shared.lock();
            if url.is_empty() {
                st.webhook = None;
            } else {
                if !url.starts_with("https://") && !url.starts_with("http://") {
                    return bad("bad webhook: invalid URL");
                }
                let allowed = match param_json(p, "allowed_updates") {
                    Value::Array(a) => a
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                    _ => vec![],
                };
                st.webhook = Some(WebhookState {
                    url,
                    secret_token: param_str(p, "secret_token").map(str::to_string),
                    allowed_updates: allowed,
                });
            }
            Ok(json!(true))
        }
        "deleteWebhook" => {
            let mut st = shared.lock();
            st.webhook = None;
            if param_bool(p, "drop_pending_updates") == Some(true) {
                st.updates.clear();
            }
            Ok(json!(true))
        }
        "getWebhookInfo" => {
            let st = shared.lock();
            let mut info = json!({
                "url": st.webhook.as_ref().map(|w| w.url.clone()).unwrap_or_default(),
                "has_custom_certificate": false,
                "pending_update_count": st.updates.len(),
            });
            if let Some(w) = &st.webhook {
                info["allowed_updates"] = json!(w.allowed_updates);
                info["max_connections"] = json!(40);
            }
            Ok(info)
        }
        "sendMessage" => {
            let chat = need_chat()?;
            let text = param_str(p, "text").unwrap_or("");
            if text.trim().is_empty() {
                return bad("message text is empty");
            }
            if text.chars().count() > 4096 {
                return bad("message is too long");
            }
            let mut st = shared.lock();
            Ok(message(&mut st, chat, json!({ "text": text })))
        }
        "editMessageText" => {
            let chat = need_chat()?;
            let mid = param_i64(p, "message_id").ok_or((
                400,
                "Bad Request: message_id is required".to_string(),
                None,
            ))?;
            let text = param_str(p, "text").unwrap_or("");
            if text.trim().is_empty() {
                return bad("message text is empty");
            }
            Ok(json!({
                "message_id": mid,
                "from": user_json(&bot_user()),
                "chat": chat_json(chat),
                "date": now(),
                "edit_date": now(),
                "text": text,
            }))
        }
        "answerCallbackQuery" => {
            if param_str(p, "callback_query_id").is_none() {
                return bad("callback_query_id is required");
            }
            Ok(json!(true))
        }
        "sendPhoto" | "sendDocument" => {
            let chat = need_chat()?;
            let field = if method == "sendPhoto" {
                "photo"
            } else {
                "document"
            };
            let upload = files.iter().find(|f| f.field == field);
            let by_id = param_str(p, field).map(str::to_string);
            if upload.is_none() && by_id.is_none() {
                return bad(&format!("there is no {field} in the request"));
            }
            let mut st = shared.lock();
            let (fid, uid) = match &by_id {
                Some(id) => (id.clone(), format!("u-{id}")),
                None => file_ids(&mut st, if field == "photo" { "Photo" } else { "Doc" }),
            };
            let mut extra = json!({});
            if let Some(c) = param_str(p, "caption") {
                extra["caption"] = json!(c);
            }
            if field == "photo" {
                extra["photo"] = json!([{
                    "file_id": fid, "file_unique_id": uid, "width": 512, "height": 512,
                    "file_size": upload.map(|u| u.data.len()).unwrap_or(0),
                }]);
            } else {
                extra["document"] = json!({
                    "file_id": fid,
                    "file_unique_id": uid,
                    "file_name": upload.map(|u| u.filename.clone()).unwrap_or_else(|| "file".into()),
                    "mime_type": upload.map(|u| u.content_type.clone()).unwrap_or_default(),
                    "file_size": upload.map(|u| u.data.len()).unwrap_or(0),
                });
            }
            Ok(message(&mut st, chat, extra))
        }
        "deleteMessage" => {
            need_chat()?;
            if param_i64(p, "message_id").is_none() {
                return bad("message_id is required");
            }
            Ok(json!(true))
        }
        "sendInvoice" | "createInvoiceLink" => {
            let inv: InvoiceParams = match serde_json::from_value(p.clone()) {
                Ok(i) => i,
                Err(e) => return bad(&format!("invoice parameters: {e}")),
            };
            if inv.title.is_empty() || inv.description.is_empty() || inv.payload.is_empty() {
                return bad("title, description and payload are required");
            }
            if inv.prices.is_empty() || inv.prices.iter().any(|x| x.amount <= 0) {
                return bad("CURRENCY_TOTAL_AMOUNT_INVALID");
            }
            if inv.currency == "XTR" && !inv.provider_token.is_empty() {
                return bad("provider_token must be empty for Telegram Stars");
            }
            let mut st = shared.lock();
            if method == "createInvoiceLink" {
                let n = st.next_id;
                st.next_id += 1;
                return Ok(json!(format!("https://t.me/$MockInvoice{n}")));
            }
            let chat = param_i64(p, "chat_id").ok_or((
                400,
                "Bad Request: chat_id is required".to_string(),
                None,
            ))?;
            let total: i64 = inv.prices.iter().map(|x| x.amount).sum();
            Ok(message(
                &mut st,
                chat,
                json!({ "invoice": {
                    "title": inv.title, "description": inv.description,
                    "start_parameter": "", "currency": inv.currency, "total_amount": total,
                }}),
            ))
        }
        "answerPreCheckoutQuery" => {
            let Some(qid) = param_str(p, "pre_checkout_query_id") else {
                return bad("pre_checkout_query_id is required");
            };
            let ok = param_bool(p, "ok").unwrap_or(false);
            if !ok && param_str(p, "error_message").is_none_or(str::is_empty) {
                return bad("error_message is required when ok is false");
            }
            let pending = shared.lock().pending_payments.remove(qid);
            if let (true, Some(pp)) = (ok, pending) {
                let mid = {
                    let mut st = shared.lock();
                    let id = st.next_message_id;
                    st.next_message_id += 1;
                    id
                };
                let upd = successful_payment_update(
                    &pp.user,
                    mid,
                    &pp.payload,
                    &pp.currency,
                    pp.total_amount,
                    &pp.charge_id,
                );
                let mut st = shared.lock();
                let id = st.next_update_id;
                st.next_update_id += 1;
                let mut upd = upd;
                upd["update_id"] = json!(id);
                st.updates.push_back(upd);
                drop(st);
                shared.updates_tx.send_modify(|v| *v += 1);
            }
            Ok(json!(true))
        }
        "refundStarPayment" => {
            if param_i64(p, "user_id").is_none()
                || param_str(p, "telegram_payment_charge_id").is_none_or(str::is_empty)
            {
                return bad("user_id and telegram_payment_charge_id are required");
            }
            Ok(json!(true))
        }
        "setMyCommands" => {
            let cmds = param_json(p, "commands");
            if !cmds.is_array() {
                return bad("commands must be an array");
            }
            shared.lock().commands = cmds;
            Ok(json!(true))
        }
        "getMyCommands" => Ok(shared.lock().commands.clone()),
        _ => Err((404, "Not Found: method not found".into(), None)),
    }
}

async fn get_updates(shared: &Shared, p: &Value) -> Answer {
    if shared.lock().webhook.is_some() {
        return Err((
            409,
            "Conflict: can't use getUpdates method while webhook is active; use deleteWebhook to delete the webhook first".into(),
            None,
        ));
    }
    let offset = param_i64(p, "offset");
    let timeout = param_i64(p, "timeout").unwrap_or(0).clamp(0, 50) as u64;
    let limit = param_i64(p, "limit").unwrap_or(100).clamp(1, 100) as usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    let mut rx = shared.updates_tx.subscribe();
    loop {
        rx.borrow_and_update();
        {
            let mut st = shared.lock();
            if let Some(o) = offset.filter(|o| *o > 0) {
                st.updates.retain(|u| {
                    u.get("update_id")
                        .and_then(Value::as_i64)
                        .is_none_or(|id| id >= o)
                });
            }
            if !st.updates.is_empty() {
                return Ok(Value::Array(
                    st.updates.iter().take(limit).cloned().collect(),
                ));
            }
        }
        if tokio::time::timeout_at(deadline, rx.changed())
            .await
            .is_err()
        {
            return Ok(json!([]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::{BotApi, SendOptions};
    use crate::util::SecretString;

    fn api(mock: &MockTelegram) -> BotApi {
        BotApi::new(
            &mock.api_base(),
            SecretString::new(MOCK_BOT_TOKEN),
            HttpClient::new(),
        )
    }

    #[tokio::test]
    async fn simulated_stars_payment_flow() {
        let mock = MockTelegram::start().await;
        let api = api(&mock);
        let user = super::super::tg_user(42, "Иван");
        let inv = crate::payments::stars::invoice_params(
            "11111111-2222-3333-4444-555555555555",
            crate::Money::rubles(300),
            200,
            "Nyqorix VPN",
        );
        api.send_invoice(42, &inv, None).await.unwrap();
        let sim = mock.pay_last_invoice(&user).unwrap();
        let ups = api.get_updates(None, 0).await.unwrap();
        let pcq = ups[0].pre_checkout_query.as_ref().unwrap();
        assert_eq!(pcq.id, sim.query_id);
        assert_eq!(pcq.total_amount, 200);
        assert_eq!(pcq.currency, "XTR");
        assert_eq!(pcq.invoice_payload, inv.payload);
        let next = ups[0].update_id + 1;
        // Nothing more until the bot answers the pre-checkout query.
        assert!(api.get_updates(Some(next), 0).await.unwrap().is_empty());
        api.answer_pre_checkout_query(&sim.query_id, true, None)
            .await
            .unwrap();
        let ups = api.get_updates(Some(next), 0).await.unwrap();
        let sp = ups[0]
            .message
            .as_ref()
            .unwrap()
            .successful_payment
            .clone()
            .unwrap();
        assert_eq!(sp.telegram_payment_charge_id, sim.charge_id);
        assert_eq!(sp.total_amount, 200);

        // A refused pre-checkout ends the payment.
        let sim = mock.pay_invoice(&user, "p-2", "XTR", 10);
        api.answer_pre_checkout_query(&sim.query_id, false, Some("Счёт устарел"))
            .await
            .unwrap();
        let ups = api
            .get_updates(Some(ups[0].update_id + 1), 0)
            .await
            .unwrap();
        assert_eq!(ups.len(), 1, "only the pre-checkout query");
        assert!(ups[0].pre_checkout_query.is_some());
    }

    #[tokio::test]
    async fn webhook_mode_and_delivery() {
        let mock = MockTelegram::start().await;
        let api = api(&mock);
        // A tiny receiver standing in for the portal's /tg/webhook.
        type Received = Arc<Mutex<Vec<(Option<String>, Value)>>>;
        let got: Received = Arc::default();
        let g = got.clone();
        let app = Router::new().route(
            "/tg/webhook",
            axum::routing::post(move |h: axum::http::HeaderMap, Json(v): Json<Value>| {
                let g = g.clone();
                async move {
                    let secret = h
                        .get("x-telegram-bot-api-secret-token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    g.lock().unwrap().push((secret, v));
                    StatusCode::OK
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        api.set_webhook(&format!("http://{addr}/tg/webhook"), "secret-secret-secret")
            .await
            .unwrap();
        // getUpdates conflicts with an active webhook, like in Telegram.
        let e = api.get_updates(None, 0).await.unwrap_err();
        assert!(
            matches!(e, crate::telegram::TelegramError::Api { code: 409, .. }),
            "{e}"
        );
        let user = super::super::tg_user(7, "A");
        let (status, _) = mock
            .deliver_webhook(text_update(&user, 1, "/start"))
            .await
            .unwrap();
        assert_eq!(status, 200);
        let got = got.lock().unwrap().clone();
        assert_eq!(got[0].0.as_deref(), Some("secret-secret-secret"));
        assert_eq!(got[0].1["message"]["text"], "/start");
        assert!(got[0].1["update_id"].as_i64().is_some());
        api.delete_webhook(true).await.unwrap();
        assert!(mock.webhook().is_none());
        assert!(api.get_updates(None, 0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn recording_helpers() {
        let mock = MockTelegram::start().await;
        let api = api(&mock);
        let kb = crate::telegram::InlineKeyboardMarkup::default().row(vec![
            crate::telegram::InlineKeyboardButton::callback("Меню", "m:main"),
            crate::telegram::InlineKeyboardButton::url("Сайт", "https://vpn.example.com"),
        ]);
        let waiter = {
            let mock = mock.clone();
            tokio::spawn(async move {
                mock.wait_for_next("sendMessage", Duration::from_secs(5))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        api.send_message(5, "Привет", &SendOptions::markup(kb))
            .await
            .unwrap();
        let call = waiter.await.unwrap().unwrap();
        assert_eq!(call.chat_id(), Some(5));
        assert_eq!(call.text(), Some("Привет"));
        assert_eq!(call.button_data(), vec!["m:main".to_string()]);
        assert_eq!(call.buttons()[1]["url"], "https://vpn.example.com");
        assert_eq!(mock.sent_texts(5), vec!["Привет".to_string()]);
        assert_eq!(mock.calls_to_chat(5).len(), 1);
        assert!(mock
            .wait_for_calls("sendPhoto", 1, Duration::from_millis(50))
            .await
            .is_empty());
        mock.clear_calls();
        assert!(mock.calls().is_empty());
        // Unknown method and empty text are refused like by Telegram.
        assert!(api
            .send_message(5, " ", &SendOptions::default())
            .await
            .is_err());
        api.set_my_commands(&[crate::telegram::BotCommand::new("menu", "Меню")])
            .await
            .unwrap();
        let mut c = api.get_my_commands().await.unwrap();
        assert_eq!(c.remove(0).command, "menu");
    }
}

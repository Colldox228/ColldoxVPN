//! Typed Telegram Bot API client (design §8).
//!
//! * Every call is a POST to `{api_base}/bot<token>/<method>`: JSON, or
//!   `multipart/form-data` when a file is uploaded.
//! * `{"ok":false,"error_code":429,"parameters":{"retry_after":N}}` → the
//!   call is repeated after `N` seconds (up to [`RetryPolicy`]).
//! * HTTP 403 → [`TelegramError::BotBlocked`]: the caller marks the user
//!   `bot_blocked`.
//! * The token is part of the URL; URLs are never logged and errors never
//!   contain them. Request parameters are not logged either (they may hold
//!   profiles).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use hyper::Method;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::types::*;
use crate::httpc::{HttpClient, Multipart};
use crate::util::SecretString;

/// Updates the bot asks for (design §8).
pub const ALLOWED_UPDATES: [&str; 4] = [
    "message",
    "callback_query",
    "pre_checkout_query",
    "my_chat_member",
];

/// Long-polling timeout for `getUpdates`, seconds.
pub const POLL_TIMEOUT_S: u32 = 25;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TelegramError {
    /// HTTP 403: the user blocked the bot (or deleted the account).
    #[error("the user blocked the bot or is unavailable (403)")]
    BotBlocked,
    /// Still rate-limited after the allowed retries.
    #[error("Telegram rate limit: retry after {0} s")]
    RetryAfter(u64),
    #[error("Telegram API error {code}: {description}")]
    Api { code: i64, description: String },
    #[error("Telegram unreachable: {0}")]
    Http(String),
    #[error("unexpected Telegram response: {0}")]
    Decode(String),
}

impl TelegramError {
    /// `editMessageText` with the same text and keyboard.
    pub fn is_message_not_modified(&self) -> bool {
        matches!(self, TelegramError::Api { code: 400, description } if description.contains("message is not modified"))
    }

    /// The message is gone (already deleted, too old to delete, wrong id).
    pub fn is_message_missing(&self) -> bool {
        matches!(self, TelegramError::Api { code: 400, description }
            if description.contains("message to delete not found")
                || description.contains("message can't be deleted")
                || description.contains("message to edit not found"))
    }
}

/// How 429 answers are retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: u32,
    /// A `retry_after` longer than this is returned as an error at once.
    pub max_wait: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            max_wait: Duration::from_secs(30),
        }
    }
}

/// A file for `sendPhoto` / `sendDocument`.
#[derive(Clone, PartialEq, Eq)]
pub enum InputFile {
    /// Uploaded with multipart.
    Upload {
        filename: String,
        content_type: String,
        data: Bytes,
    },
    /// A file already on Telegram's servers (e.g. the cached APK).
    FileId(String),
}

impl InputFile {
    pub fn png(filename: &str, data: Vec<u8>) -> Self {
        InputFile::Upload {
            filename: filename.into(),
            content_type: "image/png".into(),
            data: Bytes::from(data),
        }
    }

    pub fn bytes(filename: &str, content_type: &str, data: impl Into<Bytes>) -> Self {
        InputFile::Upload {
            filename: filename.into(),
            content_type: content_type.into(),
            data: data.into(),
        }
    }
}

impl std::fmt::Debug for InputFile {
    // The data may be a profile with private keys: never print it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InputFile::Upload { filename, data, .. } => {
                write!(f, "Upload({filename}, {} bytes)", data.len())
            }
            InputFile::FileId(id) => write!(f, "FileId({id})"),
        }
    }
}

/// Options of message-sending methods.
#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    pub reply_markup: Option<ReplyMarkup>,
    /// Show link previews (off by default).
    pub link_preview: bool,
    /// Forbid forwarding and saving (messages with keys).
    pub protect_content: bool,
}

impl SendOptions {
    pub fn markup(m: impl Into<ReplyMarkup>) -> Self {
        Self {
            reply_markup: Some(m.into()),
            ..Default::default()
        }
    }
}

#[derive(Deserialize)]
struct ResponseParameters {
    #[serde(default)]
    retry_after: Option<u64>,
}

#[derive(Deserialize)]
struct ApiResponse {
    ok: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error_code: Option<i64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    parameters: Option<ResponseParameters>,
}

enum Body {
    Json(Value),
    Multipart { content_type: String, body: Bytes },
}

/// Telegram Bot API client. Cheap to clone.
#[derive(Clone)]
pub struct BotApi {
    http: HttpClient,
    base: Arc<str>,
    token: Arc<SecretString>,
    retry: RetryPolicy,
}

impl std::fmt::Debug for BotApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotApi")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl BotApi {
    pub fn new(api_base: &str, token: SecretString, http: HttpClient) -> Self {
        Self {
            http,
            base: api_base.trim_end_matches('/').into(),
            token: Arc::new(token),
            retry: RetryPolicy::default(),
        }
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    pub fn api_base(&self) -> &str {
        &self.base
    }

    /// Bot id (the part of the token before the colon).
    pub fn bot_id(&self) -> Option<i64> {
        self.token.expose().split(':').next()?.parse().ok()
    }

    async fn request(
        &self,
        method: &str,
        body: Body,
        timeout: Duration,
    ) -> Result<Value, TelegramError> {
        let url = format!("{}/bot{}/{}", self.base, self.token.expose(), method);
        let mut attempt = 0;
        loop {
            let resp = match &body {
                Body::Json(v) => self.http.post_json(&url, &[], v, timeout).await,
                Body::Multipart { content_type, body } => {
                    self.http
                        .send(
                            Method::POST,
                            &url,
                            &[("content-type", content_type.as_str())],
                            body.clone(),
                            timeout,
                        )
                        .await
                }
            }
            .map_err(|e| TelegramError::Http(e.to_string()))?;
            if resp.status.as_u16() == 403 {
                return Err(TelegramError::BotBlocked);
            }
            let parsed: ApiResponse = serde_json::from_slice(&resp.body).map_err(|_| {
                TelegramError::Decode(format!(
                    "{method}: HTTP {} without Bot API JSON",
                    resp.status
                ))
            })?;
            if parsed.ok {
                return Ok(parsed.result.unwrap_or(Value::Null));
            }
            let code = parsed.error_code.unwrap_or(resp.status.as_u16() as i64);
            if code == 403 {
                return Err(TelegramError::BotBlocked);
            }
            if code == 429 {
                let wait = parsed
                    .parameters
                    .and_then(|p| p.retry_after)
                    .unwrap_or(1)
                    .max(1);
                if attempt >= self.retry.max_retries
                    || Duration::from_secs(wait) > self.retry.max_wait
                {
                    return Err(TelegramError::RetryAfter(wait));
                }
                attempt += 1;
                tracing::warn!(
                    method,
                    wait_s = wait,
                    attempt,
                    "Telegram rate limit, retrying"
                );
                tokio::time::sleep(Duration::from_secs(wait)).await;
                continue;
            }
            return Err(TelegramError::Api {
                code,
                description: parsed.description.unwrap_or_default(),
            });
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, TelegramError> {
        let v = self
            .request(method, Body::Json(params), Duration::from_secs(30))
            .await?;
        serde_json::from_value(v).map_err(|e| TelegramError::Decode(format!("{method}: {e}")))
    }

    fn base_params(chat_id: i64, opts: &SendOptions) -> Map<String, Value> {
        let mut p = Map::new();
        p.insert("chat_id".into(), json!(chat_id));
        p.insert("parse_mode".into(), json!("HTML"));
        if let Some(m) = &opts.reply_markup {
            p.insert("reply_markup".into(), json!(m));
        }
        if opts.protect_content {
            p.insert("protect_content".into(), json!(true));
        }
        p
    }

    pub async fn get_me(&self) -> Result<User, TelegramError> {
        self.call("getMe", json!({})).await
    }

    /// Long polling. `offset` = last `update_id` + 1.
    pub async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_s: u32,
    ) -> Result<Vec<Update>, TelegramError> {
        let mut p = json!({ "timeout": timeout_s, "allowed_updates": ALLOWED_UPDATES });
        if let Some(o) = offset {
            p["offset"] = json!(o);
        }
        let v = self
            .request(
                "getUpdates",
                Body::Json(p),
                Duration::from_secs(timeout_s as u64 + 15),
            )
            .await?;
        // One malformed update must not stall the bot: skip it, keep the rest.
        let items = match v {
            Value::Array(a) => a,
            _ => return Err(TelegramError::Decode("getUpdates: not an array".into())),
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let id = item.get("update_id").and_then(Value::as_i64);
            match serde_json::from_value::<Update>(item) {
                Ok(u) => out.push(u),
                Err(e) => {
                    tracing::warn!(update_id = ?id, error = %e, "skipping an update the portal cannot parse");
                    if let Some(id) = id {
                        // Keep the id so the caller advances the offset.
                        out.push(Update {
                            update_id: id,
                            message: None,
                            edited_message: None,
                            callback_query: None,
                            pre_checkout_query: None,
                            my_chat_member: None,
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    pub async fn set_webhook(&self, url: &str, secret_token: &str) -> Result<(), TelegramError> {
        let _: bool = self
            .call(
                "setWebhook",
                json!({
                    "url": url,
                    "secret_token": secret_token,
                    "allowed_updates": ALLOWED_UPDATES,
                    "max_connections": 40,
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn delete_webhook(&self, drop_pending_updates: bool) -> Result<(), TelegramError> {
        let _: bool = self
            .call(
                "deleteWebhook",
                json!({ "drop_pending_updates": drop_pending_updates }),
            )
            .await?;
        Ok(())
    }

    pub async fn get_webhook_info(&self) -> Result<WebhookInfo, TelegramError> {
        self.call("getWebhookInfo", json!({})).await
    }

    /// `parse_mode = HTML`: escape user text with [`super::escape_html`].
    pub async fn send_message(
        &self,
        chat_id: i64,
        text: &str,
        opts: &SendOptions,
    ) -> Result<Message, TelegramError> {
        let mut p = Self::base_params(chat_id, opts);
        p.insert("text".into(), json!(text));
        if !opts.link_preview {
            p.insert(
                "link_preview_options".into(),
                json!({ "is_disabled": true }),
            );
        }
        self.call("sendMessage", Value::Object(p)).await
    }

    /// Edits a message in place. «message is not modified» counts as success.
    pub async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &str,
        reply_markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<(), TelegramError> {
        let mut p = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": text,
            "parse_mode": "HTML",
            "link_preview_options": { "is_disabled": true },
        });
        if let Some(m) = reply_markup {
            p["reply_markup"] = json!(m);
        }
        match self.call::<Value>("editMessageText", p).await {
            Ok(_) => Ok(()),
            Err(e) if e.is_message_not_modified() => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub async fn answer_callback_query(
        &self,
        callback_query_id: &str,
        text: Option<&str>,
        show_alert: bool,
    ) -> Result<(), TelegramError> {
        let mut p = json!({ "callback_query_id": callback_query_id, "show_alert": show_alert });
        if let Some(t) = text {
            p["text"] = json!(t);
        }
        let _: bool = self.call("answerCallbackQuery", p).await?;
        Ok(())
    }

    async fn send_file(
        &self,
        method: &str,
        field: &str,
        chat_id: i64,
        file: &InputFile,
        caption: Option<&str>,
        opts: &SendOptions,
    ) -> Result<Message, TelegramError> {
        let mut p = Self::base_params(chat_id, opts);
        if let Some(c) = caption {
            p.insert("caption".into(), json!(c));
        }
        let v = match file {
            InputFile::FileId(id) => {
                p.insert(field.into(), json!(id));
                self.request(
                    method,
                    Body::Json(Value::Object(p)),
                    Duration::from_secs(30),
                )
                .await?
            }
            InputFile::Upload {
                filename,
                content_type,
                data,
            } => {
                let mut m = Multipart::new();
                for (k, v) in &p {
                    match v {
                        Value::String(s) => m.text(k, s),
                        other => m.text(k, &other.to_string()),
                    };
                }
                m.file(field, filename, content_type, data);
                let (content_type, body) = m.finish();
                // Uploads (the APK) may be large.
                self.request(
                    method,
                    Body::Multipart { content_type, body },
                    Duration::from_secs(300),
                )
                .await?
            }
        };
        serde_json::from_value(v).map_err(|e| TelegramError::Decode(format!("{method}: {e}")))
    }

    /// `sendPhoto` (PNG upload or `file_id`).
    pub async fn send_photo(
        &self,
        chat_id: i64,
        photo: &InputFile,
        caption: Option<&str>,
        opts: &SendOptions,
    ) -> Result<Message, TelegramError> {
        self.send_file("sendPhoto", "photo", chat_id, photo, caption, opts)
            .await
    }

    /// `sendDocument` (upload or `file_id`).
    pub async fn send_document(
        &self,
        chat_id: i64,
        document: &InputFile,
        caption: Option<&str>,
        opts: &SendOptions,
    ) -> Result<Message, TelegramError> {
        self.send_file("sendDocument", "document", chat_id, document, caption, opts)
            .await
    }

    /// Returns `false` when the message no longer exists or is too old.
    pub async fn delete_message(
        &self,
        chat_id: i64,
        message_id: i64,
    ) -> Result<bool, TelegramError> {
        match self
            .call::<bool>(
                "deleteMessage",
                json!({ "chat_id": chat_id, "message_id": message_id }),
            )
            .await
        {
            Ok(b) => Ok(b),
            Err(e) if e.is_message_missing() => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn send_invoice(
        &self,
        chat_id: i64,
        invoice: &InvoiceParams,
        reply_markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<Message, TelegramError> {
        let mut p = json!(invoice);
        p["chat_id"] = json!(chat_id);
        if let Some(m) = reply_markup {
            p["reply_markup"] = json!(m);
        }
        self.call("sendInvoice", p).await
    }

    pub async fn create_invoice_link(
        &self,
        invoice: &InvoiceParams,
    ) -> Result<String, TelegramError> {
        self.call("createInvoiceLink", json!(invoice)).await
    }

    /// Must be answered within 10 s of the query.
    pub async fn answer_pre_checkout_query(
        &self,
        query_id: &str,
        ok: bool,
        error_message: Option<&str>,
    ) -> Result<(), TelegramError> {
        let mut p = json!({ "pre_checkout_query_id": query_id, "ok": ok });
        if !ok {
            p["error_message"] = json!(error_message.unwrap_or("Платёж не может быть принят"));
        }
        let _: bool = self.call("answerPreCheckoutQuery", p).await?;
        Ok(())
    }

    pub async fn refund_star_payment(
        &self,
        user_id: i64,
        telegram_payment_charge_id: &str,
    ) -> Result<(), TelegramError> {
        let _: bool = self
            .call(
                "refundStarPayment",
                json!({ "user_id": user_id, "telegram_payment_charge_id": telegram_payment_charge_id }),
            )
            .await?;
        Ok(())
    }

    pub async fn set_my_commands(&self, commands: &[BotCommand]) -> Result<(), TelegramError> {
        let _: bool = self
            .call("setMyCommands", json!({ "commands": commands }))
            .await?;
        Ok(())
    }

    /// The command list currently shown to users (admin panel «Бот»).
    pub async fn get_my_commands(&self) -> Result<Vec<BotCommand>, TelegramError> {
        self.call("getMyCommands", json!({})).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{MockTelegram, MOCK_BOT_TOKEN};

    fn api(mock: &MockTelegram) -> BotApi {
        BotApi::new(
            &mock.api_base(),
            SecretString::new(MOCK_BOT_TOKEN),
            HttpClient::new(),
        )
        .with_retry(RetryPolicy {
            max_retries: 2,
            max_wait: Duration::from_secs(2),
        })
    }

    #[tokio::test]
    async fn methods_and_parameters() {
        let mock = MockTelegram::start().await;
        let api = api(&mock);
        assert!(!format!("{api:?}").contains(MOCK_BOT_TOKEN));
        assert_eq!(api.bot_id(), Some(1_000_001));
        let me = api.get_me().await.unwrap();
        assert!(me.is_bot);
        assert_eq!(
            me.username.as_deref(),
            Some(crate::testing::MOCK_BOT_USERNAME)
        );

        let kb = InlineKeyboardMarkup::default()
            .row(vec![InlineKeyboardButton::callback("Меню", "m:main")]);
        let m = api
            .send_message(42, "<b>Привет</b>", &SendOptions::markup(kb.clone()))
            .await
            .unwrap();
        assert_eq!(m.chat.id, 42);
        let call = mock.last_call("sendMessage").unwrap();
        assert_eq!(call.params["text"], "<b>Привет</b>");
        assert_eq!(call.params["parse_mode"], "HTML");
        assert_eq!(
            call.params["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
            "m:main"
        );
        assert_eq!(call.params["link_preview_options"]["is_disabled"], true);

        api.edit_message_text(42, m.message_id, "новый текст", Some(&kb))
            .await
            .unwrap();
        assert_eq!(
            mock.last_call("editMessageText").unwrap().params["message_id"],
            m.message_id
        );
        api.answer_callback_query("cb1", Some("Готово"), false)
            .await
            .unwrap();
        assert_eq!(
            mock.last_call("answerCallbackQuery").unwrap().params["text"],
            "Готово"
        );

        // Multipart upload with bytes, then by file_id.
        let photo = InputFile::png("qr.png", vec![0x89, b'P', b'N', b'G']);
        api.send_photo(
            42,
            &photo,
            Some("Сканируйте QR"),
            &SendOptions {
                protect_content: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let call = mock.last_call("sendPhoto").unwrap();
        assert_eq!(call.params["chat_id"], "42");
        assert_eq!(call.params["caption"], "Сканируйте QR");
        assert_eq!(call.params["protect_content"], "true");
        assert_eq!(call.files.len(), 1);
        assert_eq!(call.files[0].field, "photo");
        assert_eq!(call.files[0].filename, "qr.png");
        assert_eq!(call.files[0].data, vec![0x89, b'P', b'N', b'G']);
        let doc = api
            .send_document(
                42,
                &InputFile::bytes(
                    "nyqorix-Телефон.nyqorix",
                    "application/json",
                    b"{}".to_vec(),
                ),
                None,
                &SendOptions::default(),
            )
            .await
            .unwrap();
        let file_id = doc.document.unwrap().file_id;
        api.send_document(
            42,
            &InputFile::FileId(file_id.clone()),
            None,
            &SendOptions::default(),
        )
        .await
        .unwrap();
        let call = mock.last_call("sendDocument").unwrap();
        assert_eq!(call.params["document"], file_id);
        assert!(call.files.is_empty());

        assert!(api.delete_message(42, m.message_id).await.unwrap());

        let inv = crate::payments::stars::invoice_params(
            "pay-1",
            crate::Money::rubles(300),
            200,
            "Nyqorix VPN",
        );
        api.send_invoice(42, &inv, None).await.unwrap();
        let call = mock.last_call("sendInvoice").unwrap();
        assert_eq!(call.params["currency"], "XTR");
        assert_eq!(call.params["payload"], "pay-1");
        assert_eq!(call.params["provider_token"], "");
        assert_eq!(call.params["prices"][0]["amount"], 200);
        let link = api.create_invoice_link(&inv).await.unwrap();
        assert!(link.starts_with("https://t.me/$"));
        api.answer_pre_checkout_query("pcq", false, Some("Платёж устарел"))
            .await
            .unwrap();
        let call = mock.last_call("answerPreCheckoutQuery").unwrap();
        assert_eq!(call.params["ok"], false);
        assert_eq!(call.params["error_message"], "Платёж устарел");
        api.refund_star_payment(42, "ch_1").await.unwrap();
        api.set_my_commands(&[BotCommand::new("start", "Начать")])
            .await
            .unwrap();
        assert_eq!(
            mock.last_call("setMyCommands").unwrap().params["commands"][0]["command"],
            "start"
        );
        api.set_webhook("https://vpn.example.com/tg/webhook", "s3cr3t-s3cr3t-s3cr3t")
            .await
            .unwrap();
        let call = mock.last_call("setWebhook").unwrap();
        assert_eq!(call.params["allowed_updates"], json!(ALLOWED_UPDATES));
        assert_eq!(
            api.get_webhook_info().await.unwrap().url,
            "https://vpn.example.com/tg/webhook"
        );
        api.delete_webhook(false).await.unwrap();
        assert_eq!(api.get_webhook_info().await.unwrap().url, "");
    }

    #[tokio::test]
    async fn updates_retry_and_errors() {
        let mock = MockTelegram::start().await;
        let api = api(&mock);
        let user = crate::testing::tg_user(42, "Иван");
        mock.push_text(&user, "/start");
        mock.push_callback(&user, "m:main", 10);
        let ups = api.get_updates(None, 1).await.unwrap();
        assert_eq!(ups.len(), 2);
        assert_eq!(
            ups[0].message.as_ref().unwrap().text.as_deref(),
            Some("/start")
        );
        assert_eq!(
            mock.last_call("getUpdates").unwrap().params["allowed_updates"],
            json!(ALLOWED_UPDATES)
        );
        // Confirmed updates are not delivered again.
        let next = ups.last().unwrap().update_id + 1;
        let t = std::time::Instant::now();
        assert!(api.get_updates(Some(next), 1).await.unwrap().is_empty());
        assert!(t.elapsed() >= Duration::from_millis(900), "long poll waits");

        // 429 with retry_after → retried after the pause.
        mock.fail_next(
            "sendMessage",
            429,
            "Too Many Requests: retry after 1",
            Some(1),
        );
        let t = std::time::Instant::now();
        api.send_message(42, "x", &SendOptions::default())
            .await
            .unwrap();
        assert!(t.elapsed() >= Duration::from_secs(1));
        // Longer than allowed → error.
        mock.fail_next(
            "sendMessage",
            429,
            "Too Many Requests: retry after 60",
            Some(60),
        );
        assert_eq!(
            api.send_message(42, "x", &SendOptions::default())
                .await
                .unwrap_err(),
            TelegramError::RetryAfter(60)
        );
        // 403 → BotBlocked.
        mock.block_chat(77);
        assert_eq!(
            api.send_message(77, "x", &SendOptions::default())
                .await
                .unwrap_err(),
            TelegramError::BotBlocked
        );
        // Other errors keep code and description.
        mock.fail_next("sendMessage", 400, "Bad Request: chat not found", None);
        let e = api
            .send_message(1, "x", &SendOptions::default())
            .await
            .unwrap_err();
        assert_eq!(
            e,
            TelegramError::Api {
                code: 400,
                description: "Bad Request: chat not found".into()
            }
        );
        // «not modified» and «not found» are not errors for edit/delete.
        mock.fail_next("editMessageText", 400, "Bad Request: message is not modified: specified new message content and reply markup are exactly the same", None);
        api.edit_message_text(42, 1, "same", None).await.unwrap();
        mock.fail_next(
            "deleteMessage",
            400,
            "Bad Request: message to delete not found",
            None,
        );
        assert!(!api.delete_message(42, 1).await.unwrap());

        // A wrong token is rejected by the mock like by Telegram (401).
        let bad = BotApi::new(
            &mock.api_base(),
            SecretString::new("1:wrong"),
            HttpClient::new(),
        );
        let e = bad.get_me().await.unwrap_err();
        assert!(matches!(e, TelegramError::Api { code: 401, .. }), "{e}");
        assert!(!e.to_string().contains("wrong"));
    }

    #[tokio::test]
    async fn malformed_update_is_skipped_but_acknowledged() {
        let mock = MockTelegram::start().await;
        let api = api(&mock);
        mock.push_raw_update(json!({"update_id": 500, "message": {"message_id": "not a number"}}));
        mock.push_text(&crate::testing::tg_user(1, "A"), "hi");
        let ups = api.get_updates(None, 1).await.unwrap();
        assert_eq!(ups.len(), 2);
        assert_eq!(ups[0].update_id, 500);
        assert!(ups[0].message.is_none());
        assert_eq!(ups[1].message.as_ref().unwrap().text.as_deref(), Some("hi"));
    }
}

//! Bot API types the portal uses (a subset; unknown fields are ignored so
//! newer Bot API versions keep working).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub first_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_code: Option<String>,
}

impl User {
    /// «Имя Фамилия» (or the username, or the id) for texts.
    pub fn display_name(&self) -> String {
        let full = match &self.last_name {
            Some(l) if !l.is_empty() => format!("{} {}", self.first_name, l),
            _ => self.first_name.clone(),
        };
        let full = full.trim().to_string();
        if !full.is_empty() {
            full
        } else if let Some(u) = &self.username {
            format!("@{u}")
        } else {
            self.id.to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat {
    pub id: i64,
    /// `private`, `group`, `supergroup` or `channel`.
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
}

impl Chat {
    pub fn is_private(&self) -> bool {
        self.kind == "private"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoSize {
    pub file_id: String,
    #[serde(default)]
    pub file_unique_id: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub file_id: String,
    #[serde(default)]
    pub file_unique_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuccessfulPayment {
    pub currency: String,
    pub total_amount: i64,
    pub invoice_payload: String,
    pub telegram_payment_charge_id: String,
    #[serde(default)]
    pub provider_payment_charge_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<User>,
    pub chat: Chat,
    /// `0` for an inaccessible message in a callback query.
    #[serde(default)]
    pub date: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<Document>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<Vec<PhotoSize>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successful_payment: Option<SuccessfulPayment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message: Option<Box<Message>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    pub from: User,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_message_id: Option<String>,
    #[serde(default)]
    pub chat_instance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreCheckoutQuery {
    pub id: String,
    pub from: User,
    pub currency: String,
    pub total_amount: i64,
    pub invoice_payload: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMember {
    /// `creator`, `administrator`, `member`, `restricted`, `left`, `kicked`.
    pub status: String,
    pub user: User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMemberUpdated {
    pub chat: Chat,
    pub from: User,
    #[serde(default)]
    pub date: i64,
    pub old_chat_member: ChatMember,
    pub new_chat_member: ChatMember,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_message: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_query: Option<CallbackQuery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_checkout_query: Option<PreCheckoutQuery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_chat_member: Option<ChatMemberUpdated>,
}

impl Update {
    /// The user who caused the update.
    pub fn from_user(&self) -> Option<&User> {
        if let Some(m) = &self.message {
            return m.from.as_ref();
        }
        if let Some(m) = &self.edited_message {
            return m.from.as_ref();
        }
        if let Some(c) = &self.callback_query {
            return Some(&c.from);
        }
        if let Some(p) = &self.pre_checkout_query {
            return Some(&p.from);
        }
        self.my_chat_member.as_ref().map(|m| &m.from)
    }

    /// The chat the update belongs to, when there is one.
    pub fn chat_id(&self) -> Option<i64> {
        if let Some(m) = self.message.as_ref().or(self.edited_message.as_ref()) {
            return Some(m.chat.id);
        }
        if let Some(c) = &self.callback_query {
            return c.message.as_ref().map(|m| m.chat.id);
        }
        self.my_chat_member.as_ref().map(|m| m.chat.id)
    }
}

/// `login_url` of an inline button (Telegram Login without the widget).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginUrl {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_write_access: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineKeyboardButton {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_url: Option<LoginUrl>,
    /// Pay button; must be the first button of an invoice message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pay: Option<bool>,
}

/// `callback_data` is limited to 64 bytes by Telegram.
pub const MAX_CALLBACK_DATA: usize = 64;

impl InlineKeyboardButton {
    /// A button that sends `data` back as a callback query.
    ///
    /// # Panics
    /// If `data` is longer than 64 bytes — a programming error, since all
    /// callback data is built from fixed prefixes and ids (design §8).
    pub fn callback(text: impl Into<String>, data: impl Into<String>) -> Self {
        let data = data.into();
        assert!(
            !data.is_empty() && data.len() <= MAX_CALLBACK_DATA,
            "callback_data must be 1..=64 bytes: {data:?}"
        );
        Self {
            text: text.into(),
            callback_data: Some(data),
            url: None,
            login_url: None,
            pay: None,
        }
    }

    pub fn url(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            callback_data: None,
            url: Some(url.into()),
            login_url: None,
            pay: None,
        }
    }

    pub fn login(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            callback_data: None,
            url: None,
            login_url: Some(LoginUrl {
                url: url.into(),
                forward_text: None,
                bot_username: None,
                request_write_access: None,
            }),
            pay: None,
        }
    }

    pub fn pay(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            callback_data: None,
            url: None,
            login_url: None,
            pay: Some(true),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineKeyboardMarkup {
    pub inline_keyboard: Vec<Vec<InlineKeyboardButton>>,
}

impl InlineKeyboardMarkup {
    pub fn new(rows: Vec<Vec<InlineKeyboardButton>>) -> Self {
        Self {
            inline_keyboard: rows,
        }
    }

    /// Appends a row (builder style).
    pub fn row(mut self, row: Vec<InlineKeyboardButton>) -> Self {
        self.inline_keyboard.push(row);
        self
    }
}

/// Asks the client to show a reply field («ждём число в следующем
/// сообщении»).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForceReply {
    pub force_reply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_field_placeholder: Option<String>,
}

impl ForceReply {
    pub fn new(placeholder: Option<&str>) -> Self {
        Self {
            force_reply: true,
            input_field_placeholder: placeholder.map(str::to_string),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReplyMarkup {
    Inline(InlineKeyboardMarkup),
    ForceReply(ForceReply),
}

impl From<InlineKeyboardMarkup> for ReplyMarkup {
    fn from(m: InlineKeyboardMarkup) -> Self {
        ReplyMarkup::Inline(m)
    }
}

impl From<ForceReply> for ReplyMarkup {
    fn from(m: ForceReply) -> Self {
        ReplyMarkup::ForceReply(m)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabeledPrice {
    pub label: String,
    pub amount: i64,
}

/// Parameters shared by `sendInvoice` and `createInvoiceLink`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvoiceParams {
    pub title: String,
    pub description: String,
    /// The payment id (returned in `pre_checkout_query` and
    /// `successful_payment`).
    pub payload: String,
    /// Empty for Telegram Stars.
    pub provider_token: String,
    /// `XTR` for Telegram Stars.
    pub currency: String,
    pub prices: Vec<LabeledPrice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotCommand {
    pub command: String,
    pub description: String,
}

impl BotCommand {
    pub fn new(command: &str, description: &str) -> Self {
        Self {
            command: command.into(),
            description: description.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookInfo {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub has_custom_certificate: bool,
    #[serde(default)]
    pub pending_update_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_date: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_updates: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_real_update_shapes() {
        let u: Update = serde_json::from_value(json!({
            "update_id": 10,
            "message": {
                "message_id": 5, "date": 1700000000,
                "from": {"id": 42, "is_bot": false, "first_name": "Иван", "username": "ivan", "language_code": "ru"},
                "chat": {"id": 42, "type": "private", "first_name": "Иван"},
                "text": "/start ref_abcd1234",
                "entities": [{"type": "bot_command", "offset": 0, "length": 6}]
            }
        }))
        .unwrap();
        assert_eq!(u.from_user().unwrap().id, 42);
        assert_eq!(u.chat_id(), Some(42));
        assert!(u.message.as_ref().unwrap().chat.is_private());

        let pay: Update = serde_json::from_value(json!({
            "update_id": 11,
            "message": {
                "message_id": 6, "date": 1, "chat": {"id": 42, "type": "private"},
                "from": {"id": 42, "is_bot": false, "first_name": "Иван"},
                "successful_payment": {"currency": "XTR", "total_amount": 200,
                    "invoice_payload": "p-1", "telegram_payment_charge_id": "ch_1",
                    "provider_payment_charge_id": ""}
            }
        }))
        .unwrap();
        let sp = pay.message.unwrap().successful_payment.unwrap();
        assert_eq!(sp.total_amount, 200);

        // Callback on an inaccessible (date 0) message.
        let cb: Update = serde_json::from_value(json!({
            "update_id": 12,
            "callback_query": {"id": "q1", "from": {"id": 7, "is_bot": false, "first_name": "A"},
                "message": {"message_id": 3, "date": 0, "chat": {"id": 7, "type": "private"}},
                "chat_instance": "ci", "data": "m:main"}
        }))
        .unwrap();
        assert_eq!(cb.chat_id(), Some(7));
        assert_eq!(cb.callback_query.unwrap().data.as_deref(), Some("m:main"));

        let pre: Update = serde_json::from_value(json!({
            "update_id": 13,
            "pre_checkout_query": {"id": "pc", "from": {"id": 7, "is_bot": false, "first_name": "A"},
                "currency": "XTR", "total_amount": 200, "invoice_payload": "p-1"}
        }))
        .unwrap();
        assert_eq!(pre.from_user().unwrap().id, 7);
        assert_eq!(pre.chat_id(), None);

        let member: Update = serde_json::from_value(json!({
            "update_id": 14,
            "my_chat_member": {"chat": {"id": 7, "type": "private"},
                "from": {"id": 7, "is_bot": false, "first_name": "A"}, "date": 5,
                "old_chat_member": {"status": "member", "user": {"id": 1, "is_bot": true, "first_name": "Bot"}},
                "new_chat_member": {"status": "kicked", "user": {"id": 1, "is_bot": true, "first_name": "Bot"}}}
        }))
        .unwrap();
        assert_eq!(
            member.my_chat_member.unwrap().new_chat_member.status,
            "kicked"
        );
    }

    #[test]
    fn keyboards_serialize_compactly() {
        let kb = InlineKeyboardMarkup::default()
            .row(vec![
                InlineKeyboardButton::callback("💳 Пополнить", "m:topup"),
                InlineKeyboardButton::url("🌐 Личный кабинет", "https://vpn.example.com/cabinet"),
            ])
            .row(vec![InlineKeyboardButton::pay("Оплатить")]);
        let v = serde_json::to_value(ReplyMarkup::from(kb)).unwrap();
        assert_eq!(
            v,
            json!({"inline_keyboard": [
                [{"text": "💳 Пополнить", "callback_data": "m:topup"},
                 {"text": "🌐 Личный кабинет", "url": "https://vpn.example.com/cabinet"}],
                [{"text": "Оплатить", "pay": true}]
            ]})
        );
        let fr = serde_json::to_value(ReplyMarkup::from(ForceReply::new(Some("300")))).unwrap();
        assert_eq!(
            fr,
            json!({"force_reply": true, "input_field_placeholder": "300"})
        );
    }

    #[test]
    #[should_panic(expected = "callback_data")]
    fn callback_data_limit() {
        InlineKeyboardButton::callback("x", "d".repeat(65));
    }

    #[test]
    fn display_names() {
        let mut u = User {
            id: 5,
            is_bot: false,
            first_name: "Иван".into(),
            last_name: Some("Петров".into()),
            username: Some("ivan".into()),
            language_code: None,
        };
        assert_eq!(u.display_name(), "Иван Петров");
        u.first_name.clear();
        u.last_name = None;
        assert_eq!(u.display_name(), "@ivan");
        u.username = None;
        assert_eq!(u.display_name(), "5");
    }
}

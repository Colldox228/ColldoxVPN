//! Telegram Bot API: typed client ([`api::BotApi`]) and types.

pub mod api;
pub mod types;

pub use api::{
    BotApi, InputFile, RetryPolicy, SendOptions, TelegramError, ALLOWED_UPDATES, POLL_TIMEOUT_S,
};
pub use types::*;

/// Escapes text for `parse_mode = HTML` (and HTML attributes): `&`, `<`,
/// `>`, `"`. Every piece of user-provided text (names, device names,
/// broadcast-free text) goes through it.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// `https://t.me/<bot>?start=<param>` deep link.
pub fn start_link(bot_username: &str, param: &str) -> String {
    format!("https://t.me/{bot_username}?start={param}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_escaping() {
        assert_eq!(
            escape_html("<b>Tom & \"Jerry\"</b>"),
            "&lt;b&gt;Tom &amp; &quot;Jerry&quot;&lt;/b&gt;"
        );
        assert_eq!(escape_html("Телефон 1"), "Телефон 1");
        assert_eq!(escape_html("&amp;"), "&amp;amp;");
        assert_eq!(
            start_link("Nyqorix_vpn_bot", "ref_abcd1234"),
            "https://t.me/Nyqorix_vpn_bot?start=ref_abcd1234"
        );
    }
}

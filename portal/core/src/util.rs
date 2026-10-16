//! Small helpers: hashing, random tokens, secrets that never print, dates
//! without a time-zone database, text validation.

use std::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroizing;

/// Seconds in a day.
pub const DAY: i64 = 86_400;

/// Current Unix time in seconds (UTC).
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Lower-case hex SHA-256 (tokens and session ids are stored hashed).
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, data))
}

/// SHA-256 as raw bytes.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let d = ring::digest::digest(&ring::digest::SHA256, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Fills `buf` from the system CSPRNG (ring `SystemRandom`).
pub fn random_bytes(buf: &mut [u8]) {
    SystemRandom::new()
        .fill(buf)
        .expect("system random number generator is available");
}

/// 32 random bytes, base64url without padding (43 characters): login
/// tokens, session ids, CSRF tokens.
pub fn random_token() -> String {
    let mut b = Zeroizing::new([0u8; 32]);
    random_bytes(&mut b[..]);
    URL_SAFE_NO_PAD.encode(&b[..])
}

/// `len` characters from `[a-z0-9]` without modulo bias (referral codes).
pub fn random_code(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        random_bytes(&mut buf);
        for &b in &buf {
            // 252 = 7 * 36: reject the tail so every symbol is equally likely.
            if b < 252 && out.len() < len {
                out.push(ALPHABET[(b % 36) as usize] as char);
            }
        }
    }
    out
}

/// A secret text (token) read from a file. `Debug`/`Display` never print
/// the value; memory is wiped on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    pub fn new(s: impl Into<String>) -> Self {
        Self(Zeroizing::new(s.into()))
    }

    /// The secret value. Callers must not log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString(<redacted>)")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Text for names and short labels: trimmed, `1..=max_chars` characters,
/// no control characters.
pub fn clean_text(s: &str, max_chars: usize) -> Option<String> {
    let t = s.trim();
    let n = t.chars().count();
    (n >= 1 && n <= max_chars && !t.chars().any(char::is_control)).then(|| t.to_string())
}

/// Truncates to at most `max_bytes` bytes on a character boundary.
pub fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Truncates to at most `max_chars` characters.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Percent-encodes a query parameter value (RFC 3986 unreserved characters
/// pass through).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Days since 1970-01-01 → (year, month, day) in the proleptic Gregorian
/// calendar (H. Hinnant's `civil_from_days`).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (year, month, day) → days since 1970-01-01.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `12.11.2026` in the zone `tz_offset_min` minutes east of UTC.
pub fn format_date(ts: i64, tz_offset_min: i32) -> String {
    let local = ts + tz_offset_min as i64 * 60;
    let (y, m, d) = civil_from_days(local.div_euclid(DAY));
    format!("{d:02}.{m:02}.{y}")
}

/// `12.11.2026 14:05` in the zone `tz_offset_min` minutes east of UTC.
pub fn format_datetime(ts: i64, tz_offset_min: i32) -> String {
    let local = ts + tz_offset_min as i64 * 60;
    let secs = local.rem_euclid(DAY);
    format!(
        "{} {:02}:{:02}",
        format_date(ts, tz_offset_min),
        secs / 3600,
        secs % 3600 / 60
    )
}

/// Start of the local day containing `ts`, as a Unix timestamp.
pub fn local_day_start(ts: i64, tz_offset_min: i32) -> i64 {
    let off = tz_offset_min as i64 * 60;
    (ts + off).div_euclid(DAY) * DAY - off
}

/// Whole days left until `expires_at`, rounded up (`0` once expired).
pub fn days_left(expires_at: i64, now: i64) -> i64 {
    if expires_at <= now {
        0
    } else {
        (expires_at - now + DAY - 1) / DAY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        // 2026-11-12 00:00:00 UTC
        let ts = days_from_civil(2026, 11, 12) * DAY;
        assert_eq!(ts, 1_794_441_600);
        assert_eq!(format_date(ts, 0), "12.11.2026");
        assert_eq!(format_datetime(ts + 3600 + 5 * 60, 180), "12.11.2026 04:05");
        // Moscow is ahead: 22:30 UTC is already the next day there.
        assert_eq!(format_date(ts - 90 * 60, 180), "12.11.2026");
        assert_eq!(format_date(ts - 90 * 60, 0), "11.11.2026");
        assert_eq!(format_date(0, 0), "01.01.1970");
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        for z in [-1000_i64, 0, 59, 60, 11_016, 20_000, 30_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(local_day_start(ts + 100, 0), ts);
        assert_eq!(local_day_start(ts + 100, 180), ts - 180 * 60);
        assert_eq!(days_left(ts + DAY + 1, ts), 2);
        assert_eq!(days_left(ts + DAY, ts), 1);
        assert_eq!(days_left(ts, ts), 0);
        assert_eq!(days_left(ts - 5, ts), 0);
    }

    #[test]
    fn tokens_and_codes() {
        let t = random_token();
        assert_eq!(t.len(), 43);
        assert_ne!(t, random_token());
        let c = random_code(8);
        assert_eq!(c.len(), 8);
        assert!(c
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn secret_string_is_redacted() {
        let s = SecretString::new("123:ABC");
        assert_eq!(format!("{s:?}"), "SecretString(<redacted>)");
        assert_eq!(format!("{s}"), "<redacted>");
        assert_eq!(s.expose(), "123:ABC");
    }

    #[test]
    fn text_helpers() {
        assert_eq!(clean_text("  Телефон ", 32).as_deref(), Some("Телефон"));
        assert_eq!(clean_text("", 32), None);
        assert_eq!(clean_text("a\nb", 32), None);
        assert_eq!(clean_text(&"я".repeat(32), 32).map(|s| s.len()), Some(64));
        assert_eq!(clean_text(&"я".repeat(33), 32), None);
        assert_eq!(truncate_bytes("ёжик", 3), "ё");
        assert_eq!(truncate_chars("ёжик", 2), "ёж");
        assert_eq!(percent_encode("tg:1 a/б"), "tg%3A1%20a%2F%D0%B1");
    }
}

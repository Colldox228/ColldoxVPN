//! Sending files: device profiles (design §8 «Выдача профиля») and the
//! Android APK («Скачать приложение»).
//!
//! A profile contains private keys. It goes to the user as a QR code
//! (PNG), a file and — for the Nyqorix app — a link in monospace; every one
//! of these messages is put into `scheduled_deletes` and removed after
//! `profile_message_ttl_min`. Nothing of it is logged or stored.

use std::path::Path;

use nyqorix_portal_core::domain::{IssuedDevice, Platform, Settings};
use nyqorix_portal_core::qr;
use nyqorix_portal_core::telegram::{InputFile, Message, SendOptions, TelegramError};
use serde::{Deserialize, Serialize};

use crate::runtime::Bot;
use crate::texts::{esc, plural};

/// Longest link sent as a text message (Telegram allows 4096 characters).
const MAX_LINK_MESSAGE: usize = 3800;
/// Bots may upload files up to 50 MB.
pub const MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
/// `kv` key of the cached APK `file_id`.
pub const KV_APK_FILE_ID: &str = "bot_apk_file_id";
pub const APK_MIME: &str = "application/vnd.android.package-archive";

fn ttl_text(min: u32) -> String {
    format!(
        "{min} {}",
        plural(min as i64, ["минуту", "минуты", "минут"])
    )
}

impl Bot {
    async fn schedule_key_message(&self, chat: i64, m: &Message, delete_at: i64) {
        if let Err(e) = self
            .app()
            .portal
            .schedule_delete(chat, m.message_id, delete_at)
            .await
        {
            // The message would stay: try to remove it right away instead.
            tracing::error!(
                chat,
                code = e.code(),
                "could not schedule deletion of a key message"
            );
            let _ = self.app().telegram.delete_message(chat, m.message_id).await;
        }
    }

    /// Sends a freshly issued profile (QR, file, link) and schedules the
    /// deletion of every message.
    pub(crate) async fn deliver_profile(
        &self,
        chat: i64,
        issued: &IssuedDevice,
        s: &Settings,
    ) -> Result<(), TelegramError> {
        let tg = &self.app().telegram;
        let ttl_min = s.profile_message_ttl_min.max(1);
        let delete_at = self.app().portal.now() + ttl_min as i64 * 60;
        let name = esc(&issued.device.name);
        let ttl = ttl_text(ttl_min);
        // The QR picture may be forwarded by mistake: protect it.
        let protected = SendOptions {
            protect_content: true,
            ..Default::default()
        };
        let plain = SendOptions::default();
        match issued.device.platform {
            Platform::Nyqorix => {
                match qr::png(&issued.link) {
                    Ok(png) => {
                        let caption = format!(
                            "📷 <b>{name}</b> — профиль Nyqorix VPN\n\nВ приложении: «Добавить профиль» → «Сканировать» и наведите камеру на код. На этом же телефоне удобнее открыть файл ниже.\n⏳ Сообщения с ключами удалятся через {ttl}."
                        );
                        let m = tg
                            .send_photo(
                                chat,
                                &InputFile::png("nyqorix-qr.png", png),
                                Some(&caption),
                                &protected,
                            )
                            .await?;
                        self.schedule_key_message(chat, &m, delete_at).await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "profile link does not fit a QR code; sending the file only")
                    }
                }
                let caption = format!(
                    "📄 Файл профиля «{name}»: откройте его в приложении Nyqorix VPN — «Добавить профиль» → «Выбрать файл»."
                );
                let m = tg
                    .send_document(
                        chat,
                        &InputFile::bytes(
                            &issued.profile_filename(),
                            "application/json",
                            issued.profile_json.clone().into_bytes(),
                        ),
                        Some(&caption),
                        &plain,
                    )
                    .await?;
                self.schedule_key_message(chat, &m, delete_at).await;
                if issued.link.len() <= MAX_LINK_MESSAGE {
                    let text = format!(
                        "🔗 Ссылка профиля — нажмите, чтобы скопировать, затем в приложении «Добавить профиль» → «Ссылка» → «Вставить»:\n\n<code>{}</code>\n\n⚠️ Никому не пересылайте: это ваш ключ доступа.",
                        esc(&issued.link)
                    );
                    let m = tg.send_message(chat, &text, &plain).await?;
                    self.schedule_key_message(chat, &m, delete_at).await;
                }
            }
            Platform::Wireguard => {
                let conf = issued.wireguard_conf.as_deref().unwrap_or_default();
                match qr::png(conf) {
                    Ok(png) => {
                        let caption = format!(
                            "📷 <b>{name}</b> — WireGuard\n\nНа телефоне: в приложении WireGuard нажмите «+» → «Создать из QR-кода» и отсканируйте код. На компьютере импортируйте файл ниже: «Импорт туннелей из файла».\n⏳ Сообщения с ключами удалятся через {ttl}."
                        );
                        let m = tg
                            .send_photo(
                                chat,
                                &InputFile::png("wireguard-qr.png", png),
                                Some(&caption),
                                &protected,
                            )
                            .await?;
                        self.schedule_key_message(chat, &m, delete_at).await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "WireGuard config does not fit a QR code; sending the file only")
                    }
                }
                let caption = format!(
                    "📄 Конфигурация WireGuard «{name}». Никому не пересылайте: это ваш ключ доступа."
                );
                let m = tg
                    .send_document(
                        chat,
                        &InputFile::bytes(
                            &issued.wireguard_filename(),
                            "text/plain",
                            conf.as_bytes().to_vec(),
                        ),
                        Some(&caption),
                        &plain,
                    )
                    .await?;
                self.schedule_key_message(chat, &m, delete_at).await;
            }
        }
        Ok(())
    }
}

/// The APK the bot can send: `data_dir/downloads/<app_file>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApkFile {
    pub path: std::path::PathBuf,
    pub size: u64,
    /// Identifies the version for the `file_id` cache.
    pub cache_key: String,
}

/// The configured APK file, when it exists and Telegram accepts its size.
pub fn local_apk(downloads: &Path, s: &Settings) -> Option<ApkFile> {
    let name = s.app_file.trim();
    // Only a plain file name inside the downloads directory.
    if name.is_empty()
        || Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name)
        || name.starts_with('.')
    {
        return None;
    }
    let path = downloads.join(name);
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_UPLOAD_BYTES {
        return None;
    }
    Some(ApkFile {
        cache_key: format!("{name}|{}|{}", s.app_sha256.trim(), meta.len()),
        path,
        size: meta.len(),
    })
}

#[derive(Serialize, Deserialize)]
struct CachedFileId {
    key: String,
    file_id: String,
}

/// Name the user sees: `Nyqorix-VPN-1.4.0.apk`.
pub fn apk_display_name(s: &Settings) -> String {
    let v: String = s
        .app_version
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(32)
        .collect();
    if v.is_empty() {
        "Nyqorix-VPN.apk".into()
    } else {
        format!("Nyqorix-VPN-{v}.apk")
    }
}

impl Bot {
    /// Sends the APK: by the cached `file_id` when it belongs to the
    /// current file, otherwise uploads it and caches the new `file_id`.
    pub(crate) async fn send_apk(
        &self,
        chat: i64,
        apk: &ApkFile,
        s: &Settings,
    ) -> Result<(), crate::BotError> {
        let tg = &self.app().telegram;
        let portal = &self.app().portal;
        let mut caption = format!("📦 <b>{}</b> для Android", esc(&s.brand_name));
        if !s.app_version.trim().is_empty() {
            caption.push_str(&format!(" — версия {}", esc(s.app_version.trim())));
        }
        if !s.app_sha256.trim().is_empty() {
            caption.push_str(&format!(
                "\nSHA-256: <code>{}</code>",
                esc(s.app_sha256.trim())
            ));
        }
        caption.push_str(
            "\n\nОткройте файл и разрешите установку из этого источника, если телефон спросит.",
        );
        let cached = portal
            .kv_get(KV_APK_FILE_ID)
            .await?
            .and_then(|v| serde_json::from_str::<CachedFileId>(&v).ok())
            .filter(|c| c.key == apk.cache_key);
        if let Some(c) = cached {
            match tg
                .send_document(
                    chat,
                    &InputFile::FileId(c.file_id),
                    Some(&caption),
                    &SendOptions::default(),
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(e @ (TelegramError::BotBlocked | TelegramError::RetryAfter(_))) => {
                    return Err(e.into())
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cached APK file_id rejected; uploading again");
                    portal.kv_delete(KV_APK_FILE_ID).await?;
                }
            }
        }
        let data = tokio::fs::read(&apk.path).await.map_err(|e| {
            nyqorix_portal_core::PortalError::Internal(format!("reading the APK: {e}"))
        })?;
        let m = tg
            .send_document(
                chat,
                &InputFile::bytes(&apk_display_name(s), APK_MIME, data),
                Some(&caption),
                &SendOptions::default(),
            )
            .await?;
        if let Some(doc) = m.document {
            let v = serde_json::to_string(&CachedFileId {
                key: apk.cache_key.clone(),
                file_id: doc.file_id,
            })
            .unwrap_or_default();
            portal.kv_set(KV_APK_FILE_ID, &v).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apk_file_checks() {
        let dir = tempfile_dir();
        let mut s = Settings::default();
        assert_eq!(local_apk(&dir, &s), None, "no file configured");
        s.app_file = "../etc/passwd".into();
        assert_eq!(local_apk(&dir, &s), None, "no paths");
        s.app_file = "nyqorix.apk".into();
        assert_eq!(local_apk(&dir, &s), None, "missing file");
        std::fs::write(dir.join("nyqorix.apk"), b"PK\x03\x04data").unwrap();
        s.app_sha256 = "ab".into();
        let a = local_apk(&dir, &s).unwrap();
        assert_eq!(a.size, 8);
        assert_eq!(a.cache_key, "nyqorix.apk|ab|8");
        std::fs::write(dir.join("empty.apk"), b"").unwrap();
        s.app_file = "empty.apk".into();
        assert_eq!(local_apk(&dir, &s), None, "empty file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apk_names() {
        let mut s = Settings::default();
        assert_eq!(apk_display_name(&s), "Nyqorix-VPN.apk");
        s.app_version = "1.4.0 <beta>".into();
        assert_eq!(apk_display_name(&s), "Nyqorix-VPN-1.4.0beta.apk");
        assert_eq!(ttl_text(15), "15 минут");
        assert_eq!(ttl_text(1), "1 минуту");
        assert_eq!(ttl_text(2), "2 минуты");
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "nyqorix-bot-test-{}-{}",
            std::process::id(),
            nyqorix_portal_core::util::random_code(8)
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}

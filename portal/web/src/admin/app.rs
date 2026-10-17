//! `/admin/app`: the Android application release.
//!
//! * `POST /admin/app` — multipart upload of the APK (≤ 200 MiB; this route
//!   alone raises the body limit). The administrator is checked before the
//!   body is read, the CSRF field must come before the file, the file is
//!   streamed to a temporary file in `data_dir/downloads` while its SHA-256
//!   is computed, and must start with the ZIP signature `PK\x03\x04`. Then
//!   it is renamed into place, the settings (`app_file`, `app_sha256`,
//!   `app_size`, `app_version`, `app_changelog`) are updated, the previous
//!   file is removed, and the upload is audited;
//! * `POST /admin/app/link` — an external download URL instead of (or in
//!   addition to) the file, version and changelog; can remove the file.

use std::path::{Path as FsPath, PathBuf};

use askama::Template;
use axum::extract::multipart::{Field, MultipartError};
use axum::extract::{FromRequest, Multipart, Request, State};
use axum::http::header::CONTENT_LENGTH;
use axum::http::StatusCode;
use axum::response::Response;
use nyqorix_portal_core::domain::admin_actor;
use nyqorix_portal_core::AppState;
use serde::Deserialize;
use serde_json::{json, Map};
use tokio::io::AsyncWriteExt;

use super::{admin_ctx, AdminCtx, AdminForm};
use crate::ctx::{csrf_failed, Ctx, FlashKind};
use crate::render::{page_status, redirect_error, redirect_flash};
use crate::views;

/// Largest APK accepted.
pub(crate) const MAX_APK_BYTES: u64 = 200 * 1024 * 1024;
/// Body limit of the upload route: the file plus the other form fields.
pub(crate) const UPLOAD_BODY_LIMIT: usize = MAX_APK_BYTES as usize + 64 * 1024;
/// ZIP local file header: every APK starts with it.
pub(crate) const ZIP_MAGIC: [u8; 4] = *b"PK\x03\x04";

const MAX_VERSION_CHARS: usize = 32;
const MAX_CHANGELOG_CHARS: usize = 3500;

#[derive(Template)]
#[template(path = "admin/app.html")]
struct AppTpl<'a> {
    ctx: &'a Ctx,
    a: &'a AdminCtx,
    error: String,
    version: String,
    changelog: String,
    file: String,
    file_present: bool,
    size: String,
    sha256: String,
    external_url: String,
    max_size: String,
}

fn render(app: &AppState, a: &AdminCtx, error: String, status: StatusCode) -> Response {
    let s = &a.ctx.settings;
    let path = file_path(app, &s.app_file);
    let on_disk = path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .filter(|m| m.is_file());
    let tpl = AppTpl {
        ctx: &a.ctx,
        a,
        error,
        version: s.app_version.clone(),
        changelog: s.app_changelog.clone(),
        file: s.app_file.clone(),
        file_present: on_disk.is_some(),
        size: match (s.app_size, &on_disk) {
            (n, _) if n > 0 => views::file_size(n),
            (_, Some(m)) => views::file_size(m.len() as i64),
            _ => String::new(),
        },
        sha256: s.app_sha256.clone(),
        external_url: s.app_external_url.clone(),
        max_size: views::file_size(MAX_APK_BYTES as i64),
    };
    page_status(&a.ctx, status, &tpl)
}

/// `GET /admin/app`
pub(super) async fn show(State(app): State<AppState>, super::Admin(a): super::Admin) -> Response {
    render(&app, &a, String::new(), StatusCode::OK)
}

/// A safe file name in the downloads directory.
fn valid_file_name(f: &str) -> bool {
    !f.is_empty()
        && f.len() <= 128
        && !f.starts_with('.')
        && f.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn file_path(app: &AppState, name: &str) -> Option<PathBuf> {
    valid_file_name(name).then(|| app.config.downloads_dir().join(name))
}

/// `nyqorix-vpn-1.4.0.apk`
pub(crate) fn apk_file_name(version: &str, sha256: &str) -> String {
    let v: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(32)
        .collect();
    let v = v.trim_start_matches('.');
    if v.is_empty() {
        format!("nyqorix-vpn-{}.apk", &sha256[..sha256.len().min(12)])
    } else {
        format!("nyqorix-vpn-{v}.apk")
    }
}

fn line_ok(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.chars().any(char::is_control)
}

fn text_ok(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.chars().any(|c| c.is_control() && c != '\n')
}

/// Removes the temporary file unless the upload is kept.
struct TempFile {
    path: PathBuf,
    keep: bool,
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A file received completely.
struct Stored {
    tmp: TempFile,
    size: u64,
    sha256: String,
}

enum UploadError {
    TooLarge,
    NotZip,
    Empty,
    Io(String),
    Body(String),
}

impl UploadError {
    fn from_multipart(e: MultipartError) -> Self {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            UploadError::TooLarge
        } else {
            UploadError::Body(e.body_text())
        }
    }
}

/// Streams the file field to a temporary file with SHA-256 and the size
/// and signature checks.
async fn store(dir: &FsPath, mut field: Field<'_>) -> Result<Stored, UploadError> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| UploadError::Io(e.to_string()))?;
    let mut rnd = [0u8; 8];
    nyqorix_portal_core::util::random_bytes(&mut rnd);
    let tmp = TempFile {
        path: dir.join(format!(".upload-{}.part", hex::encode(rnd))),
        keep: false,
    };
    let mut file = tokio::fs::File::create(&tmp.path)
        .await
        .map_err(|e| UploadError::Io(e.to_string()))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut size: u64 = 0;
    let mut head: Vec<u8> = Vec::with_capacity(4);
    while let Some(chunk) = field.chunk().await.map_err(UploadError::from_multipart)? {
        size += chunk.len() as u64;
        if size > MAX_APK_BYTES {
            return Err(UploadError::TooLarge);
        }
        if head.len() < 4 {
            let need = 4 - head.len();
            head.extend_from_slice(&chunk[..need.min(chunk.len())]);
            if head.len() == 4 && head != ZIP_MAGIC {
                return Err(UploadError::NotZip);
            }
        }
        ctx.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| UploadError::Io(e.to_string()))?;
    }
    if size == 0 {
        return Err(UploadError::Empty);
    }
    if head.len() < 4 {
        return Err(UploadError::NotZip);
    }
    file.flush()
        .await
        .map_err(|e| UploadError::Io(e.to_string()))?;
    file.sync_all()
        .await
        .map_err(|e| UploadError::Io(e.to_string()))?;
    Ok(Stored {
        tmp,
        size,
        sha256: hex::encode(ctx.finish().as_ref()),
    })
}

/// A short text field, read with a size cap.
async fn small_text(mut field: Field<'_>, max_bytes: usize) -> Result<String, UploadError> {
    let mut buf = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(UploadError::from_multipart)? {
        if buf.len() + chunk.len() > max_bytes {
            return Err(UploadError::Body("field too long".into()));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| UploadError::Body("not UTF-8".into()))
}

fn upload_error(app: &AppState, a: &AdminCtx, e: UploadError) -> Response {
    let (status, msg) = match e {
        UploadError::TooLarge => (
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "Файл больше {}. Загрузите APK поменьше или укажите внешнюю ссылку.",
                views::file_size(MAX_APK_BYTES as i64)
            ),
        ),
        UploadError::NotZip => (
            StatusCode::BAD_REQUEST,
            "Это не APK: файл приложения Android — ZIP-архив и начинается с «PK». Проверьте, что выбран файл .apk."
                .to_string(),
        ),
        UploadError::Empty => (
            StatusCode::BAD_REQUEST,
            "Файл не выбран или пустой.".to_string(),
        ),
        UploadError::Io(err) => {
            tracing::error!(code = "internal", error = %err, "APK upload: cannot write the file");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Не удалось сохранить файл на сервере (нет места или прав на каталог загрузок).".to_string(),
            )
        }
        UploadError::Body(err) => {
            tracing::info!(error = %err, "APK upload: malformed form");
            (
                StatusCode::BAD_REQUEST,
                "Форма загрузки повреждена или прервана. Обновите страницу и попробуйте снова."
                    .to_string(),
            )
        }
    };
    render(app, a, msg, status)
}

/// `POST /admin/app` (multipart: `csrf`, `version`, `changelog`, `apk`).
pub(super) async fn upload(State(app): State<AppState>, req: Request) -> Response {
    let (mut parts, body) = req.into_parts();
    let a = match admin_ctx(&mut parts, &app).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let declared = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > UPLOAD_BODY_LIMIT as u64) {
        return upload_error(&app, &a, UploadError::TooLarge);
    }
    let req = Request::from_parts(parts, body);
    let mut mp = match Multipart::from_request(req, &app).await {
        Ok(m) => m,
        Err(e) => {
            tracing::info!(error = %e, "APK upload: not a multipart form");
            return upload_error(&app, &a, UploadError::Body(e.to_string()));
        }
    };
    let session = a.ctx.session.clone();
    let mut csrf_ok = false;
    let mut version = String::new();
    let mut changelog = String::new();
    let mut stored: Option<Stored> = None;
    loop {
        let field = match mp.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return upload_error(&app, &a, UploadError::from_multipart(e)),
        };
        let name = field.name().unwrap_or("").to_string();
        let res = match name.as_str() {
            "csrf" => small_text(field, 256).await.map(|v| {
                csrf_ok = session.as_ref().is_some_and(|s| s.check_csrf(v.trim()));
            }),
            "version" => small_text(field, 256)
                .await
                .map(|v| version = v.trim().to_string()),
            "changelog" => small_text(field, 16 * 1024)
                .await
                .map(|v| changelog = v.replace("\r\n", "\n").trim().to_string()),
            "apk" => {
                if !csrf_ok {
                    return csrf_failed(&a.ctx);
                }
                let has_name = field.file_name().is_some_and(|n| !n.is_empty());
                if !has_name {
                    // An empty file input still sends the part.
                    continue;
                }
                store(&app.config.downloads_dir(), field)
                    .await
                    .map(|s| stored = Some(s))
            }
            _ => small_text(field, 16 * 1024).await.map(|_| ()),
        };
        if let Err(e) = res {
            return upload_error(&app, &a, e);
        }
    }
    if !csrf_ok {
        return csrf_failed(&a.ctx);
    }
    let Some(mut st) = stored else {
        return upload_error(&app, &a, UploadError::Empty);
    };
    if version.is_empty() || !line_ok(&version, MAX_VERSION_CHARS) {
        return render(
            &app,
            &a,
            format!("Укажите версию приложения: до {MAX_VERSION_CHARS} символов, например 1.4.0."),
            StatusCode::BAD_REQUEST,
        );
    }
    if !text_ok(&changelog, MAX_CHANGELOG_CHARS) {
        return render(
            &app,
            &a,
            format!("Список изменений: до {MAX_CHANGELOG_CHARS} символов."),
            StatusCode::BAD_REQUEST,
        );
    }
    let name = apk_file_name(&version, &st.sha256);
    let dir = app.config.downloads_dir();
    let dest = dir.join(&name);
    if let Err(e) = tokio::fs::rename(&st.tmp.path, &dest).await {
        return upload_error(&app, &a, UploadError::Io(e.to_string()));
    }
    st.tmp.keep = true;
    let old = a.ctx.settings.app_file.clone();
    let mut patch = Map::new();
    patch.insert("app_file".into(), json!(name));
    patch.insert("app_sha256".into(), json!(st.sha256));
    patch.insert("app_size".into(), json!(st.size));
    patch.insert("app_version".into(), json!(version));
    patch.insert("app_changelog".into(), json!(changelog));
    if let Err(e) = app.portal.admin_update_settings(a.user(), &patch).await {
        if old != name {
            let _ = tokio::fs::remove_file(&dest).await;
        }
        return redirect_error(&a.ctx, "/admin/app", &e);
    }
    if old != name {
        if let Some(p) = file_path(&app, &old) {
            if let Err(e) = tokio::fs::remove_file(&p).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(error = %e, "previous APK not removed");
                }
            }
        }
    }
    if let Err(e) = app
        .portal
        .audit(
            &admin_actor(a.user()),
            "app.upload",
            Some(&name),
            Some(&format!(
                "{version}, {} байт, sha256 {}",
                st.size, st.sha256
            )),
        )
        .await
    {
        tracing::warn!(code = e.code(), error = %e, "audit of app.upload failed");
    }
    tracing::info!(file = %name, size = st.size, "APK uploaded");
    redirect_flash(
        &a.ctx,
        "/admin/app",
        FlashKind::Ok,
        &format!(
            "Версия {version} загружена: {}. Бот и страница загрузки уже отдают новый файл.",
            views::file_size(st.size as i64)
        ),
    )
}

#[derive(Deserialize)]
pub(super) struct LinkForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    changelog: String,
    #[serde(default)]
    drop_file: String,
}

/// `POST /admin/app/link` — external URL, version and changelog; can
/// remove the uploaded file (then `/download` uses the link).
pub(super) async fn link(
    State(app): State<AppState>,
    AdminForm(a, f): AdminForm<LinkForm>,
) -> Response {
    let back = "/admin/app";
    let mut patch = Map::new();
    patch.insert("app_external_url".into(), json!(f.url.trim()));
    patch.insert("app_version".into(), json!(f.version.trim()));
    patch.insert(
        "app_changelog".into(),
        json!(f.changelog.replace("\r\n", "\n").trim()),
    );
    let drop_file = f.drop_file == "1";
    let old = a.ctx.settings.app_file.clone();
    if drop_file {
        patch.insert("app_file".into(), json!(""));
        patch.insert("app_sha256".into(), json!(""));
        patch.insert("app_size".into(), json!(0));
    }
    match app.portal.admin_update_settings(a.user(), &patch).await {
        Ok(_) => {
            if drop_file {
                if let Some(p) = file_path(&app, &old) {
                    let _ = tokio::fs::remove_file(p).await;
                }
            }
            redirect_flash(
                &a.ctx,
                back,
                FlashKind::Ok,
                if drop_file {
                    "Сохранено; загруженный файл удалён, скачивание идёт по внешней ссылке."
                } else {
                    "Сведения о приложении сохранены."
                },
            )
        }
        Err(e) => redirect_error(&a.ctx, back, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_limits() {
        assert_eq!(apk_file_name("1.4.0", "abcdef"), "nyqorix-vpn-1.4.0.apk");
        assert_eq!(apk_file_name("../../x y", "ab"), "nyqorix-vpn-xy.apk");
        assert_eq!(
            apk_file_name("", "0123456789abcdef"),
            "nyqorix-vpn-0123456789ab.apk"
        );
        assert!(valid_file_name(&apk_file_name("2.0-beta_1", "")));
        assert!(!valid_file_name(".upload-1.part"));
        assert!(!valid_file_name("../etc"));
        assert_eq!(MAX_APK_BYTES, 209_715_200);
        assert!(line_ok("1.4.0", 32) && !line_ok("1.4\n", 32));
        assert!(text_ok("- a\n- b", 100) && !text_ok("a\u{7}", 100));
    }
}

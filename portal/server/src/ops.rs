//! Administrative commands of `nyqorix-portal` that work offline (no
//! Telegram, no control plane): `init`, `check-config`, `add-owner`,
//! `login-link`.
//!
//! They may run as root (`sudo nyqorix-portal …`) while the service runs as
//! `nyqorix-portal`: a database file this command has to create is handed
//! to the owner of its directory, and SQLite itself gives the `-wal`/`-shm`
//! files it creates as root the owner of the database file, so the service
//! can always open what a command touched.

use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use nyqorix_portal_core::config::{BotMode, PortalConfig, Secrets};
use nyqorix_portal_core::control::{ControlPlane, HttpControlPlane};
use nyqorix_portal_core::db::Db;
use nyqorix_portal_core::domain::login::LoginPurpose;
use nyqorix_portal_core::domain::{Clock, PortalDeps, TgUser, User};
use nyqorix_portal_core::httpc::HttpClient;
use nyqorix_portal_core::telegram::BotApi;
use nyqorix_portal_core::util::SecretString;
use nyqorix_portal_core::{Portal, PortalError};

/// Name given to an owner registered before they ever wrote to the bot;
/// their real name replaces it on the first `/start`.
pub const OWNER_PLACEHOLDER_NAME: &str = "Владелец";

/// Effective user id of this process (Linux `/proc/self/status`).
pub fn effective_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|rest| rest.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
}

/// Running as root: a missing database file is created here (mode 0600)
/// and given to the owner of its directory (the service user), instead of
/// being left to root.
pub fn prepare_database_file(path: &Path) -> Result<()> {
    if path.exists() || effective_uid() != Some(0) {
        return Ok(());
    }
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => return Ok(()),
    };
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let owner = std::fs::metadata(dir).with_context(|| format!("reading {}", dir.display()))?;
    if owner.uid() == 0 {
        return Ok(());
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    std::os::unix::fs::chown(path, Some(owner.uid()), Some(owner.gid()))
        .with_context(|| format!("chown {}", path.display()))?;
    Ok(())
}

/// The domain facade on the configured database, without network clients:
/// what the offline commands need (users, login tokens). The Telegram and
/// control plane clients exist but are never called.
pub fn open_offline(config: &PortalConfig) -> Result<Portal> {
    prepare_database_file(&config.database)?;
    let db = Db::open(&config.database)?;
    let http = HttpClient::new();
    let control: Arc<dyn ControlPlane> = Arc::new(HttpControlPlane::new(
        &config.control.url,
        SecretString::new("offline"),
        http.clone(),
    ));
    let telegram = BotApi::new(
        &config.telegram.api_base,
        SecretString::new("0:offline"),
        http,
    );
    Ok(Portal::new(PortalDeps {
        db,
        config: config.clone(),
        control,
        telegram,
        cryptobot: None,
        clock: Clock::System,
    }))
}

/// The owner's user row, created with a placeholder name if they have not
/// written to the bot yet (so a sign-in link can be made for them).
pub async fn ensure_owner_user(portal: &Portal, tg_id: i64) -> Result<(User, bool)> {
    if !portal.config().is_owner(tg_id) {
        bail!("{tg_id} is not in telegram.owners");
    }
    match portal.user_by_tg(tg_id).await {
        Ok(u) => Ok((u, false)),
        Err(PortalError::NotFound) => {
            let tg = TgUser {
                id: tg_id,
                username: None,
                first_name: OWNER_PLACEHOLDER_NAME.into(),
                last_name: None,
            };
            let (u, created) = portal.upsert_tg_user(&tg, None).await?;
            Ok((u, created))
        }
        Err(e) => Err(e.into()),
    }
}

/// What `init` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitReport {
    pub database: PathBuf,
    pub schema_version: i64,
    /// Ids added to `telegram.owners` by `--owner`.
    pub owners_added: Vec<i64>,
    /// Owners whose user row was created now.
    pub owners_registered: Vec<i64>,
}

/// `init`: adds `extra_owners` to the configuration, creates or migrates
/// the database and registers every owner. Idempotent.
pub async fn init(config_path: &Path, extra_owners: &[i64]) -> Result<InitReport> {
    let mut owners_added = vec![];
    for &o in extra_owners {
        if add_owner_to_file(config_path, o)? {
            owners_added.push(o);
        }
    }
    let config = PortalConfig::load(config_path)?;
    let portal = open_offline(&config)?;
    let mut owners_registered = vec![];
    for &o in &config.telegram.owners {
        if ensure_owner_user(&portal, o).await?.1 {
            owners_registered.push(o);
        }
    }
    Ok(InitReport {
        database: config.database.clone(),
        schema_version: portal.db().schema_version()?,
        owners_added,
        owners_registered,
    })
}

/// Base URL of the site for links: `public_url`, or the local listener
/// (reachable through `ssh -L`).
pub fn site_base(config: &PortalConfig) -> String {
    if config.has_public_site() {
        return config.public_url.clone();
    }
    let l = config.listen;
    let ip = if l.ip().is_unspecified() {
        if l.is_ipv4() {
            "127.0.0.1".to_string()
        } else {
            "[::1]".to_string()
        }
    } else if l.is_ipv6() {
        format!("[{}]", l.ip())
    } else {
        l.ip().to_string()
    };
    format!("http://{ip}:{}", l.port())
}

/// `login-link`: a one-time sign-in link (10 minutes) for the user with
/// this Telegram id — to the cabinet, or with `admin` to the admin panel
/// (admins only). Owners who never wrote to the bot are registered first.
pub async fn login_link(portal: &Portal, tg_id: i64, admin: bool) -> Result<String> {
    let user = if portal.config().is_owner(tg_id) {
        ensure_owner_user(portal, tg_id).await?.0
    } else {
        match portal.user_by_tg(tg_id).await {
            Ok(u) => u,
            Err(PortalError::NotFound) => bail!(
                "пользователь с Telegram id {tg_id} не найден: он должен сначала написать боту /start"
            ),
            Err(e) => return Err(e.into()),
        }
    };
    let purpose = if admin {
        LoginPurpose::Admin
    } else {
        LoginPurpose::Lk
    };
    let token = match portal.create_login_token(user.id, purpose).await {
        Ok(t) => t,
        Err(PortalError::Forbidden) => bail!(
            "у пользователя {tg_id} нет прав администратора (владельцы — telegram.owners в конфигурации)"
        ),
        Err(PortalError::Blocked) => bail!("пользователь {tg_id} заблокирован"),
        Err(e) => return Err(e.into()),
    };
    Ok(nyqorix_portal_bot::login_link(
        &site_base(portal.config()),
        &token,
    ))
}

/// `check-config`: the configuration parses and validates, every secret
/// file it needs exists with private permissions and has the right shape.
/// Returns a summary for the operator (no secrets in it).
pub fn check_config(config_path: &Path) -> Result<Vec<String>> {
    let config = PortalConfig::load(config_path)?;
    let secrets = Secrets::load(&config)?;
    let mut out = vec![format!("конфигурация: {}", config_path.display())];
    out.push(format!("адрес службы: {}", config.listen));
    if config.has_public_site() {
        out.push(format!("сайт: {}", config.public_url));
    } else {
        out.push("сайт: только локально (public_url пуст)".into());
    }
    out.push(format!(
        "бот: {}",
        match config.telegram.mode {
            BotMode::Polling => "long polling",
            BotMode::Webhook => "webhook",
        }
    ));
    out.push(format!("Bot API: {}", config.telegram.api_base));
    out.push(format!(
        "владельцы: {}",
        if config.telegram.owners.is_empty() {
            "нет (админка недоступна; добавьте: nyqorix-portal add-owner <tg_id>)".to_string()
        } else {
            config
                .telegram
                .owners
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    out.push(format!("база данных: {}", config.database.display()));
    out.push(format!("control plane: {}", config.control.url));
    let mut pay = vec![];
    if config.payments.stars.enabled {
        pay.push("Telegram Stars".to_string());
    }
    if secrets.cryptobot_token.is_some() {
        pay.push(format!(
            "CryptoBot ({})",
            config.payments.cryptobot.assets.join(", ")
        ));
    }
    out.push(format!(
        "оплата: {}",
        if pay.is_empty() {
            "выключена".to_string()
        } else {
            pay.join(", ")
        }
    ));
    Ok(out)
}

// ---- telegram.owners in portal.toml --------------------------------------------------

/// `[name]` of a table header line (not `[[array]]`), comments ignored.
fn table_header(line: &str) -> Option<&str> {
    let l = strip_comment(line).trim();
    if l.starts_with("[[") {
        return Some("");
    }
    l.strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .map(str::trim)
}

fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    }
}

/// Key of a `key = value` line (bare or quoted).
fn key_of(line: &str) -> Option<&str> {
    let l = strip_comment(line);
    let (k, _) = l.split_once('=')?;
    Some(k.trim().trim_matches('"').trim_matches('\''))
}

/// Index of the line that closes the array value starting on line `start`.
fn array_end(lines: &[&str], start: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut seen = false;
    for (i, line) in lines.iter().enumerate().skip(start) {
        let l = strip_comment(line);
        let l = if i == start {
            l.split_once('=').map(|(_, v)| v).unwrap_or("")
        } else {
            l
        };
        for c in l.chars() {
            match c {
                '[' => {
                    depth += 1;
                    seen = true;
                }
                ']' => depth -= 1,
                _ => {}
            }
        }
        if seen && depth <= 0 {
            return Some(i);
        }
        if !seen && i == start {
            // `owners =` followed by a value that is not an array.
            return Some(i);
        }
    }
    None
}

/// Adds `tg_id` to `telegram.owners` in the text of portal.toml, keeping
/// everything else (comments included) as it is. `None` if it is already
/// there. The result is checked: the configuration must parse to the same
/// values plus the new owner.
pub fn add_owner_to_toml(text: &str, tg_id: i64) -> Result<Option<String>> {
    if tg_id <= 0 {
        bail!("Telegram id должен быть положительным числом (узнать свой id: @userinfobot)");
    }
    let before = PortalConfig::from_toml(text)?;
    if before.telegram.owners.contains(&tg_id) {
        return Ok(None);
    }
    let mut owners = before.telegram.owners.clone();
    owners.push(tg_id);
    let owners_line = format!(
        "owners = [{}]",
        owners
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    match lines
        .iter()
        .position(|l| table_header(l) == Some("telegram"))
    {
        None => {
            if out.last().is_some_and(|l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.push("[telegram]".into());
            out.push(owners_line);
        }
        Some(h) => {
            let end = lines[h + 1..]
                .iter()
                .position(|l| table_header(l).is_some())
                .map_or(lines.len(), |i| h + 1 + i);
            match lines[h + 1..end]
                .iter()
                .position(|l| key_of(l) == Some("owners"))
            {
                None => out.insert(h + 1, owners_line),
                Some(i) => {
                    let k = h + 1 + i;
                    let last = array_end(&lines, k)
                        .context("telegram.owners: не найдена закрывающая скобка ]")?;
                    out.splice(k..=last, [owners_line]);
                }
            }
        }
    }
    let mut new_text = out.join("\n");
    new_text.push('\n');
    let after = PortalConfig::from_toml(&new_text)
        .context("не удалось изменить telegram.owners автоматически — добавьте id вручную")?;
    let mut same = after.clone();
    same.telegram.owners = before.telegram.owners.clone();
    if after.telegram.owners != owners || same != before {
        bail!("не удалось изменить telegram.owners автоматически — добавьте id вручную");
    }
    Ok(Some(new_text))
}

/// [`add_owner_to_toml`] on the file, replaced atomically with the same
/// owner, group and mode. `false` if the id was already an owner.
pub fn add_owner_to_file(path: &Path, tg_id: i64) -> Result<bool> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let Some(new_text) =
        add_owner_to_toml(&text, tg_id).with_context(|| path.display().to_string())?
    else {
        return Ok(false);
    };
    replace_file(path, new_text.as_bytes())?;
    Ok(true)
}

/// Writes `content` to a temporary file next to `path` with the same mode,
/// owner and group, then renames it over `path`.
fn replace_file(path: &Path, content: &[u8]) -> Result<()> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let mode = meta.mode() & 0o7777;
    let res = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(content)?;
        f.sync_all()?;
        let t = std::fs::metadata(&tmp)?;
        if t.uid() != meta.uid() || t.gid() != meta.gid() {
            std::os::unix::fs::chown(&tmp, Some(meta.uid()), Some(meta.gid()))
                .with_context(|| format!("chown {}", tmp.display()))?;
        }
        // The umask may have narrowed the mode at creation.
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owners(text: &str) -> Vec<i64> {
        PortalConfig::from_toml(text).unwrap().telegram.owners
    }

    #[test]
    fn adds_owner_in_every_layout() {
        // One-line array with a comment elsewhere in the section.
        let t = "listen = \"127.0.0.1:8090\"\n\n[telegram]\n# owners\nmode = \"polling\"\nowners = [1]   # first\n\n[payments.stars]\nenabled = true\n";
        let n = add_owner_to_toml(t, 42).unwrap().unwrap();
        assert_eq!(owners(&n), vec![1, 42]);
        assert!(n.contains("# owners") && n.contains("[payments.stars]"));
        assert!(add_owner_to_toml(&n, 42).unwrap().is_none(), "idempotent");

        // Multi-line array.
        let t = "[telegram]\nowners = [\n  1,\n  2,\n]\nmode = \"polling\"\n";
        let n = add_owner_to_toml(t, 3).unwrap().unwrap();
        assert_eq!(owners(&n), vec![1, 2, 3]);
        assert!(n.contains("mode = \"polling\""));

        // Section without owners.
        let t = "[telegram]\nmode = \"polling\"\n[control]\nurl = \"http://127.0.0.1:7800\"\n";
        let n = add_owner_to_toml(t, 7).unwrap().unwrap();
        assert_eq!(owners(&n), vec![7]);
        assert_eq!(
            PortalConfig::from_toml(&n).unwrap().control.url,
            "http://127.0.0.1:7800"
        );

        // No [telegram] section at all, and an empty file.
        let t = "listen = \"127.0.0.1:8090\"\n";
        assert_eq!(owners(&add_owner_to_toml(t, 9).unwrap().unwrap()), vec![9]);
        assert_eq!(owners(&add_owner_to_toml("", 9).unwrap().unwrap()), vec![9]);

        // An `owners` key in another table is not touched.
        let t = "[payments.cryptobot]\nassets = [\"USDT\"]\n[telegram]\nmode = \"polling\"\n";
        let n = add_owner_to_toml(t, 5).unwrap().unwrap();
        assert_eq!(owners(&n), vec![5]);
    }

    #[test]
    fn refuses_bad_ids_and_bad_files() {
        assert!(add_owner_to_toml("", 0).is_err());
        assert!(add_owner_to_toml("", -5).is_err());
        assert!(add_owner_to_toml("unknown = 1", 5).is_err());
        // A layout the line editor cannot handle safely is refused, not
        // corrupted: dotted key outside the table.
        let t = "telegram.owners = [1]\n";
        if let Ok(Some(n)) = add_owner_to_toml(t, 2) {
            assert_eq!(owners(&n), vec![1, 2]);
        }
    }

    #[test]
    fn file_is_replaced_with_the_same_mode() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("portal.toml");
        std::fs::write(&p, "[telegram]\nowners = [1]\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(add_owner_to_file(&p, 2).unwrap());
        assert!(!add_owner_to_file(&p, 2).unwrap());
        assert_eq!(owners(&std::fs::read_to_string(&p).unwrap()), vec![1, 2]);
        let m = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(m, 0o640);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn site_base_for_links() {
        let mut c = PortalConfig::from_toml("").unwrap();
        assert_eq!(site_base(&c), "http://127.0.0.1:8090");
        c.listen = "0.0.0.0:9000".parse().unwrap();
        assert_eq!(site_base(&c), "http://127.0.0.1:9000");
        c.listen = "[::1]:9000".parse().unwrap();
        assert_eq!(site_base(&c), "http://[::1]:9000");
        c.public_url = "https://vpn.example.com".into();
        assert_eq!(site_base(&c), "https://vpn.example.com");
    }

    #[test]
    fn euid_is_readable() {
        assert!(effective_uid().is_some());
    }
}

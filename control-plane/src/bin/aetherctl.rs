//! `aetherctl` — administration CLI for the AetherVPN control plane.
//!
//! Talks to the admin API on 127.0.0.1:7800 using the token in
//! /etc/aethervpn/admin.token (run with sudo on the VPS, or through
//! `ssh -L 7800:127.0.0.1:7800 vps` with `--token-file` from a laptop).

use std::path::PathBuf;

use aether_control::client::AdminClient;
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use hyper::Method;
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};
use serde_json::{json, Value};

#[derive(Parser)]
#[command(
    name = "aetherctl",
    version,
    about = "Manage AetherVPN servers and devices"
)]
struct Cli {
    #[arg(
        long,
        env = "AETHER_ADMIN_URL",
        default_value = "http://127.0.0.1:7800"
    )]
    url: String,
    #[arg(
        long,
        env = "AETHER_ADMIN_TOKEN_FILE",
        default_value = "/etc/aethervpn/admin.token"
    )]
    token_file: PathBuf,
    /// Print raw JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Overall status.
    Status,
    #[command(subcommand)]
    Server(ServerCmd),
    #[command(subcommand)]
    Device(DeviceCmd),
    /// Active sessions reported by nodes.
    Sessions,
    /// Recent administrative actions.
    Audit {
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    #[command(subcommand)]
    Settings(SettingsCmd),
}

#[derive(Subcommand)]
enum ServerCmd {
    List,
    /// Register a server; prints (or writes) its node token.
    Add {
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: String,
        /// Public IP or DNS name clients connect to.
        #[arg(long)]
        host: String,
        #[arg(long)]
        country: Option<String>,
        /// Write the node token to this file (mode 0600) instead of printing it.
        #[arg(long)]
        token_out: Option<PathBuf>,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    RotateToken {
        id: String,
        #[arg(long)]
        token_out: Option<PathBuf>,
    },
    Remove {
        id: String,
    },
}

#[derive(Subcommand)]
enum DeviceCmd {
    List,
    /// Create a device and print its profile (QR code + link). Shown once.
    Add {
        name: String,
        /// Also write the profile JSON to this file (mode 0600).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Do not draw the QR code.
        #[arg(long)]
        no_qr: bool,
    },
    /// Revoke access immediately (all transports, all servers).
    Revoke {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Issue new keys (old profile stops working). Also picks up new servers.
    Reissue {
        id: String,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        no_qr: bool,
    },
    /// Delete a revoked device permanently.
    Purge {
        id: String,
    },
}

#[derive(Subcommand)]
enum SettingsCmd {
    Show,
    Set {
        /// Comma-separated DNS servers pushed to clients.
        #[arg(long, value_delimiter = ',')]
        dns: Option<Vec<String>>,
        #[arg(long)]
        allow_experimental: Option<bool>,
        /// Comma-separated: wireguard,avp-quic,avp-tls (empty = all).
        #[arg(long, value_delimiter = ',')]
        allowed_transports: Option<Vec<String>>,
    },
}

fn write_secret_file(path: &PathBuf, content: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    f.write_all(content.as_bytes())?;
    Ok(())
}

fn print_qr(data: &str) -> Result<()> {
    let code = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::L)?;
    let img = code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    println!("{img}");
    Ok(())
}

fn show_profile(v: &Value, out: Option<&PathBuf>, no_qr: bool) -> Result<()> {
    let link = v["link"].as_str().context("no link in response")?;
    let dev = &v["device"];
    println!(
        "Устройство: {} ({})",
        dev["name"].as_str().unwrap_or("?"),
        dev["id"].as_str().unwrap_or("?")
    );
    if !no_qr {
        println!("\nОтсканируйте QR-код в приложении (Добавить профиль → Сканировать QR):\n");
        print_qr(link)?;
    }
    if let Some(path) = out {
        write_secret_file(path, &serde_json::to_string_pretty(&v["profile"])?)?;
        println!("Профиль сохранён в {} (права 0600).", path.display());
    }
    println!("\nСсылка для импорта (держите в секрете — содержит ключи):\n{link}\n");
    println!("ВНИМАНИЕ: профиль показывается один раз и не хранится на сервере.");
    Ok(())
}

fn ago(ts: Option<i64>) -> String {
    match ts {
        None => "никогда".into(),
        Some(t) => {
            let d = aether_control::store::now() - t;
            if d < 60 {
                format!("{d} с назад")
            } else if d < 3600 {
                format!("{} мин назад", d / 60)
            } else {
                format!("{} ч назад", d / 3600)
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Behave like other CLI tools when output is piped into `head` etc.:
    // exit quietly instead of panicking on a closed pipe.
    // SAFETY: called before any other thread writes to stdout.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let cli = Cli::parse();
    let token = std::fs::read_to_string(&cli.token_file)
        .with_context(|| {
            format!(
                "reading admin token {} (run with sudo?)",
                cli.token_file.display()
            )
        })?
        .trim()
        .to_string();
    let c = AdminClient::new(&cli.url, token);
    let raw = cli.json;
    let print = |v: &Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());

    match cli.cmd {
        Cmd::Status => {
            let v = c.call(Method::GET, "/admin/v1/status", None).await?;
            if raw {
                print(&v);
            } else {
                println!(
                    "{} control plane v{} (revision {})",
                    v["product"].as_str().unwrap_or(""),
                    v["version"].as_str().unwrap_or(""),
                    v["revision"]
                );
                println!(
                    "Серверы:   {} (на связи: {})",
                    v["servers"], v["servers_online"]
                );
                println!(
                    "Устройства: {} (активных: {})",
                    v["devices"], v["devices_active"]
                );
                println!("Сессии:    {}", v["sessions"]);
            }
        }
        Cmd::Server(sc) => match sc {
            ServerCmd::List => {
                let v = c.call(Method::GET, "/admin/v1/servers", None).await?;
                if raw {
                    print(&v);
                } else {
                    for e in v.as_array().cloned().unwrap_or_default() {
                        let s = &e["server"];
                        let warnings = s["health"]["warnings"]
                            .as_array()
                            .map(|w| w.len())
                            .unwrap_or(0);
                        println!(
                            "{:<12} {:<16} {:<18} {} {} | на связи: {} | синхронизирован: {} | предупреждений: {} | отчёт: {}",
                            s["id"].as_str().unwrap_or(""),
                            s["name"].as_str().unwrap_or(""),
                            s["host"].as_str().unwrap_or(""),
                            s["country"].as_str().unwrap_or("--"),
                            if s["enabled"].as_bool() == Some(true) { "вкл" } else { "ВЫКЛ" },
                            if e["online"].as_bool() == Some(true) { "да" } else { "НЕТ" },
                            if e["in_sync"].as_bool() == Some(true) { "да" } else { "нет" },
                            warnings,
                            ago(s["last_seen"].as_i64()),
                        );
                    }
                }
            }
            ServerCmd::Add {
                id,
                name,
                host,
                country,
                token_out,
            } => {
                let v = c
                    .call(
                        Method::POST,
                        "/admin/v1/servers",
                        Some(json!({"id": id, "name": name, "host": host, "country": country})),
                    )
                    .await?;
                let tok = v["node_token"].as_str().context("no token")?;
                match token_out {
                    Some(p) => {
                        write_secret_file(&p, &format!("{tok}\n"))?;
                        println!("Сервер {id} добавлен. Токен узла записан в {}.", p.display());
                    }
                    None => println!("Сервер {id} добавлен.\nТокен узла (сохраните в /etc/aethervpn/node.token, права 600):\n{tok}"),
                }
            }
            ServerCmd::Enable { id } | ServerCmd::Disable { id } if id.is_empty() => {
                bail!("empty id")
            }
            ServerCmd::Enable { id } => {
                c.call(
                    Method::PATCH,
                    &format!("/admin/v1/servers/{id}"),
                    Some(json!({"enabled": true})),
                )
                .await?;
                println!("Сервер {id} включён.");
            }
            ServerCmd::Disable { id } => {
                c.call(
                    Method::PATCH,
                    &format!("/admin/v1/servers/{id}"),
                    Some(json!({"enabled": false})),
                )
                .await?;
                println!("Сервер {id} выключен: узел отключит всех клиентов при следующей синхронизации.");
            }
            ServerCmd::RotateToken { id, token_out } => {
                let v = c
                    .call(
                        Method::POST,
                        &format!("/admin/v1/servers/{id}/rotate-token"),
                        None,
                    )
                    .await?;
                let tok = v["node_token"].as_str().context("no token")?;
                match token_out {
                    Some(p) => {
                        write_secret_file(&p, &format!("{tok}\n"))?;
                        println!(
                            "Новый токен записан в {}. Перезапустите aether-node.",
                            p.display()
                        );
                    }
                    None => println!("Новый токен узла:\n{tok}"),
                }
            }
            ServerCmd::Remove { id } => {
                c.call(Method::DELETE, &format!("/admin/v1/servers/{id}"), None)
                    .await?;
                println!("Сервер {id} удалён.");
            }
        },
        Cmd::Device(dc) => match dc {
            DeviceCmd::List => {
                let v = c.call(Method::GET, "/admin/v1/devices", None).await?;
                if raw {
                    print(&v);
                } else {
                    for d in v.as_array().cloned().unwrap_or_default() {
                        let state = if d["revoked_at"].is_null() {
                            "активно".to_string()
                        } else {
                            format!("ОТОЗВАНО ({})", d["revoke_reason"].as_str().unwrap_or("-"))
                        };
                        println!(
                            "{}  {:<24} адрес #{:<5} {:<24} был в сети: {}",
                            d["id"].as_str().unwrap_or(""),
                            d["name"].as_str().unwrap_or(""),
                            d["addr_index"],
                            state,
                            ago(d["last_seen"].as_i64())
                        );
                    }
                }
            }
            DeviceCmd::Add { name, out, no_qr } => {
                let v = c
                    .call(
                        Method::POST,
                        "/admin/v1/devices",
                        Some(json!({"name": name})),
                    )
                    .await?;
                if raw {
                    print(&v);
                } else {
                    show_profile(&v, out.as_ref(), no_qr)?;
                }
            }
            DeviceCmd::Revoke { id, reason } => {
                c.call(
                    Method::POST,
                    &format!("/admin/v1/devices/{id}/revoke"),
                    Some(json!({"reason": reason})),
                )
                .await?;
                println!("Доступ устройства {id} отозван. Узлы применят изменение в течение нескольких секунд.");
            }
            DeviceCmd::Reissue { id, out, no_qr } => {
                let v = c
                    .call(
                        Method::POST,
                        &format!("/admin/v1/devices/{id}/reissue"),
                        None,
                    )
                    .await?;
                if raw {
                    print(&v);
                } else {
                    println!("Выпущены новые ключи; старый профиль больше не работает.");
                    show_profile(&v, out.as_ref(), no_qr)?;
                }
            }
            DeviceCmd::Purge { id } => {
                c.call(Method::DELETE, &format!("/admin/v1/devices/{id}"), None)
                    .await?;
                println!("Устройство {id} удалено.");
            }
        },
        Cmd::Sessions => {
            let v = c.call(Method::GET, "/admin/v1/sessions", None).await?;
            if raw {
                print(&v);
            } else {
                for s in v.as_array().cloned().unwrap_or_default() {
                    println!(
                        "{:<10} {:<38} {:<10} ↓{} ↑{} age {}s rtt {}",
                        s["server_id"].as_str().unwrap_or(""),
                        s["device_id"].as_str().unwrap_or(""),
                        s["transport"].as_str().unwrap_or(""),
                        s["tx_bytes"],
                        s["rx_bytes"],
                        s["age_s"],
                        s["rtt_ms"]
                            .as_u64()
                            .map(|r| format!("{r} ms"))
                            .unwrap_or("-".into())
                    );
                }
            }
        }
        Cmd::Audit { limit } => {
            let v = c
                .call(Method::GET, &format!("/admin/v1/audit?limit={limit}"), None)
                .await?;
            print(&v);
        }
        Cmd::Settings(sc) => match sc {
            SettingsCmd::Show => print(&c.call(Method::GET, "/admin/v1/settings", None).await?),
            SettingsCmd::Set {
                dns,
                allow_experimental,
                allowed_transports,
            } => {
                let mut cur = c.call(Method::GET, "/admin/v1/settings", None).await?;
                if let Some(d) = dns {
                    cur["dns"] = json!(d);
                }
                if let Some(a) = allow_experimental {
                    cur["allow_experimental"] = json!(a);
                }
                if let Some(t) = allowed_transports {
                    let t: Vec<String> = t.into_iter().filter(|s| !s.is_empty()).collect();
                    cur["allowed_transports"] = json!(t);
                }
                c.call(Method::PUT, "/admin/v1/settings", Some(cur.clone()))
                    .await?;
                println!("Настройки сохранены (действуют для новых и перевыпущенных профилей):");
                print(&cur);
            }
        },
    }
    Ok(())
}

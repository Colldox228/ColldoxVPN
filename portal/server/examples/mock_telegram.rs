//! A stand-in for the Telegram Bot API for the deployment test
//! (tests/deploy/run.sh): the installed `nyqorix-portal` talks to it
//! instead of api.telegram.org, so the test needs no network and no real
//! bot. It is the core crate's `MockTelegram` (records every call, serves
//! `getUpdates`) plus a small control API for the test script:
//!
//! ```text
//! mock_telegram --token-file F --api-file OUT [--control 127.0.0.1:18081]
//!   OUT gets the Bot API base URL (http://127.0.0.1:<port>) once it listens.
//!   POST /push?user=<tg_id>&name=<first name>&text=<text>  → the user writes to the bot
//!   GET  /calls?method=<m>&chat=<tg_id>                     → recorded calls (JSON)
//!   GET  /health                                            → ok
//! ```
//!
//! Test tool only: it is not part of release archives.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use nyqorix_portal_core::testing::{tg_user, MockTelegram};

struct Args {
    token_file: PathBuf,
    api_file: PathBuf,
    control: SocketAddr,
}

fn args() -> Result<Args> {
    let mut token_file = None;
    let mut api_file = None;
    let mut control: SocketAddr = "127.0.0.1:18081".parse()?;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut val = || it.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--token-file" => token_file = Some(PathBuf::from(val()?)),
            "--api-file" => api_file = Some(PathBuf::from(val()?)),
            "--control" => control = val()?.parse().context("--control")?,
            _ => bail!("unknown argument {a}"),
        }
    }
    Ok(Args {
        token_file: token_file.context("--token-file is required")?,
        api_file: api_file.context("--api-file is required")?,
        control,
    })
}

async fn push(
    State(tg): State<MockTelegram>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(id) = q.get("user").and_then(|v| v.parse::<i64>().ok()) else {
        return (StatusCode::BAD_REQUEST, "user=<tg_id> is required").into_response();
    };
    let name = q.get("name").map(String::as_str).unwrap_or("Тест");
    let text = q.get("text").map(String::as_str).unwrap_or("/start");
    let update_id = tg.push_text(&tg_user(id, name), text);
    Json(serde_json::json!({ "update_id": update_id })).into_response()
}

async fn calls(
    State(tg): State<MockTelegram>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<serde_json::Value> {
    let chat = q.get("chat").and_then(|v| v.parse::<i64>().ok());
    let list: Vec<serde_json::Value> = tg
        .calls()
        .into_iter()
        .filter(|c| q.get("method").is_none_or(|m| &c.method == m))
        .filter(|c| chat.is_none() || c.chat_id() == chat)
        .map(|c| {
            serde_json::json!({
                "method": c.method,
                "ok": c.ok,
                "chat_id": c.chat_id(),
                "text": c.text(),
                "buttons": c.buttons(),
            })
        })
        .collect();
    Json(serde_json::Value::Array(list))
}

#[tokio::main]
async fn main() -> Result<()> {
    let a = args()?;
    let token = std::fs::read_to_string(&a.token_file)
        .with_context(|| format!("reading {}", a.token_file.display()))?;
    let tg = MockTelegram::start_with_token(token.trim()).await;
    let control = tokio::net::TcpListener::bind(a.control)
        .await
        .with_context(|| format!("binding {}", a.control))?;
    let app = Router::new()
        .route("/push", post(push))
        .route("/calls", get(calls))
        .route("/health", get(|| async { "ok" }))
        .with_state(tg.clone());
    std::fs::write(&a.api_file, format!("{}\n", tg.api_base()))
        .with_context(|| format!("writing {}", a.api_file.display()))?;
    eprintln!(
        "mock Bot API on {}, control on {}",
        tg.api_base(),
        a.control
    );
    axum::serve(control, app).await?;
    Ok(())
}

//! Pull-based synchronisation with the control plane (docs/CONTROL_PLANE_API.md).
//!
//! The node only *pulls* (no inbound management port), applies a state only
//! if its revision is newer, and caches the last state on disk so that it
//! keeps serving (and keeps revoked devices out) while the control plane is
//! unreachable.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::TokioExecutor;
use nyqorix_common::api::{NodeReport, NodeState};

pub struct ControlClient {
    base: String,
    token: String,
    http: Client<HttpConnector, Full<Bytes>>,
}

impl ControlClient {
    pub fn new(base: &str, token_file: &Path) -> Result<Self> {
        if !base.starts_with("http://") {
            bail!("control.url: only http:// is supported (localhost or a management WireGuard address)");
        }
        let token = std::fs::read_to_string(token_file)
            .with_context(|| format!("reading node token {}", token_file.display()))?
            .trim()
            .to_string();
        if token.len() < 32 {
            bail!("node token in {} is too short", token_file.display());
        }
        let mut conn = HttpConnector::new();
        conn.set_connect_timeout(Some(Duration::from_secs(3)));
        let http = Client::builder(TokioExecutor::new()).build(conn);
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token,
            http,
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<(StatusCode, Bytes)> {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("{}{}", self.base, path))
            .header("authorization", format!("Bearer {}", self.token))
            .header(
                "user-agent",
                concat!("nyqorix-node/", env!("CARGO_PKG_VERSION")),
            );
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let req = req.body(Full::new(Bytes::from(body.unwrap_or_default())))?;
        let resp = tokio::time::timeout(Duration::from_secs(10), self.http.request(req))
            .await
            .context("control plane timeout")??;
        let status = resp.status();
        let limited = http_body_util::Limited::new(resp.into_body(), 16 * 1024 * 1024);
        let bytes = limited
            .collect()
            .await
            .map_err(|e| anyhow::anyhow!("reading response: {e}"))?
            .to_bytes();
        Ok((status, bytes))
    }

    /// `Ok(None)` = unchanged since `known_revision`.
    pub async fn get_state(&self, known_revision: u64) -> Result<Option<NodeState>> {
        let (st, body) = self
            .call(
                Method::GET,
                &format!("/node/v1/state?known_revision={known_revision}"),
                None,
            )
            .await?;
        match st {
            StatusCode::OK => Ok(Some(
                serde_json::from_slice(&body).context("invalid state JSON")?,
            )),
            StatusCode::NOT_MODIFIED => Ok(None),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                bail!("control plane rejected the node token")
            }
            other => bail!("control plane returned {other}"),
        }
    }

    pub async fn report(&self, r: &NodeReport) -> Result<()> {
        let (st, _) = self
            .call(
                Method::POST,
                "/node/v1/report",
                Some(serde_json::to_vec(r)?),
            )
            .await?;
        if !st.is_success() {
            bail!("report rejected: {st}");
        }
        Ok(())
    }
}

pub fn cache_path(state_dir: &Path) -> PathBuf {
    state_dir.join("state.json")
}

/// Atomic write (tmp + rename), mode 0600: the state contains preshared keys.
pub fn save_cache(state_dir: &Path, s: &NodeState) -> Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let tmp = state_dir.join("state.json.tmp");
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&serde_json::to_vec(s)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, cache_path(state_dir))?;
    Ok(())
}

pub fn load_cache(state_dir: &Path) -> Option<NodeState> {
    let text = std::fs::read_to_string(cache_path(state_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_roundtrip_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let s = NodeState {
            revision: 7,
            server_id: "x".into(),
            devices: vec![],
        };
        save_cache(d.path(), &s).unwrap();
        assert_eq!(load_cache(d.path()), Some(s));
        let mode = std::fs::metadata(cache_path(d.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

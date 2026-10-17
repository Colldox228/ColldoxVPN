//! [`FakeControlPlane`]: an in-memory [`ControlPlane`] with the semantics
//! of the real one that the portal relies on (owner filter, idempotent
//! suspend/resume, 409 for revoked devices, 404 for unknown ids, reissue
//! un-revokes and issues new keys).

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;

use crate::control::{
    ControlError, ControlPlane, CpAudit, CpDevice, CpIssued, CpServer, CpSession, CpStatus,
    NewServer, ServerPatch,
};

/// Id of the server [`FakeControlPlane::new`] starts with.
pub const FAKE_SERVER_ID: &str = "fra-1";

#[derive(Debug, Default)]
struct FakeState {
    devices: Vec<CpDevice>,
    servers: Vec<CpServer>,
    sessions: Vec<CpSession>,
    audit: Vec<CpAudit>,
    next_device: u64,
    revision: u64,
    unavailable: bool,
    failures: HashMap<String, VecDeque<ControlError>>,
    ops: Vec<String>,
    /// Profiles handed out (create + reissue).
    issued: u64,
}

/// In-memory control plane for tests.
#[derive(Debug, Default)]
pub struct FakeControlPlane {
    state: Mutex<FakeState>,
}

fn now() -> i64 {
    crate::util::unix_now()
}

fn not_found(what: &str, id: &str) -> ControlError {
    ControlError::Http {
        status: 404,
        message: format!("{what} '{id}' not found"),
    }
}

fn invalid(msg: &str) -> ControlError {
    ControlError::Http {
        status: 400,
        message: msg.into(),
    }
}

fn valid_owner(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
}

fn valid_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.len() <= 64 && !t.chars().any(char::is_control)
}

fn fake_server(id: &str, name: &str, host: &str) -> CpServer {
    CpServer {
        id: id.into(),
        name: name.into(),
        country: Some("DE".into()),
        host: host.into(),
        enabled: true,
        info: None,
        health: None,
        applied_revision: 0,
        last_seen: Some(now()),
        created_at: now(),
        online: true,
        in_sync: true,
    }
}

fn token() -> String {
    let mut b = [0u8; 32];
    crate::util::random_bytes(&mut b);
    hex::encode(b)
}

impl FakeControlPlane {
    /// One online server ([`FAKE_SERVER_ID`], last report now).
    pub fn new() -> Self {
        let s = Self::empty();
        s.lock()
            .servers
            .push(fake_server(FAKE_SERVER_ID, "Frankfurt", "203.0.113.10"));
        s
    }

    /// No servers, no devices.
    pub fn empty() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Every call fails with «connection refused» while `true`.
    pub fn set_unavailable(&self, down: bool) {
        self.lock().unavailable = down;
    }

    /// The next call of `op` (trait method name, e.g. `suspend_device`)
    /// fails with `e`.
    pub fn fail_next(&self, op: &str, e: ControlError) {
        self.lock()
            .failures
            .entry(op.into())
            .or_default()
            .push_back(e);
    }

    /// All devices (revoked included), in creation order.
    pub fn devices(&self) -> Vec<CpDevice> {
        self.lock().devices.clone()
    }

    pub fn device(&self, id: &str) -> Option<CpDevice> {
        self.lock().devices.iter().find(|d| d.id == id).cloned()
    }

    /// Devices with this owner label that are not revoked.
    pub fn active_devices_of(&self, owner: &str) -> Vec<CpDevice> {
        self.lock()
            .devices
            .iter()
            .filter(|d| d.owner.as_deref() == Some(owner) && d.revoked_at.is_none())
            .cloned()
            .collect()
    }

    /// Calls made, as `method:argument` strings (e.g. `suspend_device:dev-1`).
    pub fn ops(&self) -> Vec<String> {
        self.lock().ops.clone()
    }

    /// Profiles issued so far (create + reissue).
    pub fn issued(&self) -> u64 {
        self.lock().issued
    }

    /// The control plane's own revision counter.
    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    pub fn add_fake_server(&self, id: &str, name: &str, host: &str) {
        self.lock().servers.push(fake_server(id, name, host));
    }

    /// Sets the time of a server's last report (`None`: never reported).
    pub fn set_server_seen(&self, id: &str, last_seen: Option<i64>) {
        if let Some(s) = self.lock().servers.iter_mut().find(|s| s.id == id) {
            s.last_seen = last_seen;
            s.online = last_seen.is_some();
        }
    }

    /// Changes a server in place (e.g. sets the node's `info` and `health`
    /// as a real node would report them). Unknown ids are ignored.
    pub fn edit_server(&self, id: &str, f: impl FnOnce(&mut CpServer)) {
        if let Some(s) = self.lock().servers.iter_mut().find(|s| s.id == id) {
            f(s);
        }
    }

    /// Adds an active session as a node would report it.
    pub fn add_session(&self, server_id: &str, device_id: &str, rx_bytes: u64, tx_bytes: u64) {
        self.lock().sessions.push(CpSession {
            server_id: server_id.into(),
            device_id: device_id.into(),
            transport: "wireguard".into(),
            rx_bytes,
            tx_bytes,
            age_s: 10,
            rtt_ms: Some(30),
            reported_at: now(),
        });
    }

    pub fn clear_sessions(&self) {
        self.lock().sessions.clear();
    }

    fn enter(&self, op: &str, arg: &str) -> Result<MutexGuard<'_, FakeState>, ControlError> {
        let mut st = self.lock();
        st.ops.push(format!("{op}:{arg}"));
        if st.unavailable {
            return Err(ControlError::Unreachable(
                "cannot connect: Connection refused (os error 111)".into(),
            ));
        }
        if let Some(e) = st.failures.get_mut(op).and_then(VecDeque::pop_front) {
            return Err(e);
        }
        Ok(st)
    }

    fn issue(st: &mut FakeState, d: &CpDevice) -> CpIssued {
        st.issued += 1;
        let servers: Vec<_> = st
            .servers
            .iter()
            .filter(|s| s.enabled)
            .map(|s| super::sample_server(&s.id, &s.name, &s.host))
            .collect();
        let servers = if servers.is_empty() {
            vec![super::sample_server(
                FAKE_SERVER_ID,
                "Frankfurt",
                "203.0.113.10",
            )]
        } else {
            servers
        };
        let profile = super::profile_for(&d.id, &d.name, servers);
        CpIssued {
            device: d.clone(),
            link: profile.to_link(),
            profile,
        }
    }

    fn log(st: &mut FakeState, action: &str, target: &str) {
        let id = st.audit.len() as i64 + 1;
        st.audit.push(CpAudit {
            id,
            ts: now(),
            actor: "portal".into(),
            action: action.into(),
            target: Some(target.into()),
            detail: None,
        });
    }
}

#[async_trait]
impl ControlPlane for FakeControlPlane {
    async fn status(&self) -> Result<CpStatus, ControlError> {
        let st = self.enter("status", "")?;
        Ok(CpStatus {
            product: "Nyqorix VPN".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            revision: st.revision,
            servers: st.servers.len() as u64,
            servers_online: st.servers.iter().filter(|s| s.online).count() as u64,
            devices: st.devices.len() as u64,
            devices_active: st
                .devices
                .iter()
                .filter(|d| d.revoked_at.is_none() && !d.suspended)
                .count() as u64,
            devices_suspended: st
                .devices
                .iter()
                .filter(|d| d.revoked_at.is_none() && d.suspended)
                .count() as u64,
            sessions: st.sessions.len() as u64,
        })
    }

    async fn list_servers(&self) -> Result<Vec<CpServer>, ControlError> {
        Ok(self.enter("list_servers", "")?.servers.clone())
    }

    async fn add_server(&self, server: &NewServer) -> Result<String, ControlError> {
        let mut st = self.enter("add_server", &server.id)?;
        if st.servers.iter().any(|s| s.id == server.id) {
            return Err(ControlError::Http {
                status: 409,
                message: format!("server '{}' already exists", server.id),
            });
        }
        let mut s = fake_server(&server.id, &server.name, &server.host);
        s.country = server.country.clone();
        s.last_seen = None;
        s.online = false;
        st.servers.push(s);
        st.revision += 1;
        Self::log(&mut st, "server.add", &server.id);
        Ok(token())
    }

    async fn update_server(&self, id: &str, patch: &ServerPatch) -> Result<(), ControlError> {
        let mut st = self.enter("update_server", id)?;
        let s = st
            .servers
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| not_found("server", id))?;
        if let Some(n) = &patch.name {
            s.name = n.clone();
        }
        if let Some(h) = &patch.host {
            s.host = h.clone();
        }
        if let Some(c) = &patch.country {
            s.country = c.clone();
        }
        if let Some(e) = patch.enabled {
            s.enabled = e;
        }
        st.revision += 1;
        Ok(())
    }

    async fn remove_server(&self, id: &str) -> Result<(), ControlError> {
        let mut st = self.enter("remove_server", id)?;
        let before = st.servers.len();
        st.servers.retain(|s| s.id != id);
        if st.servers.len() == before {
            return Err(not_found("server", id));
        }
        st.sessions.retain(|s| s.server_id != id);
        st.revision += 1;
        Ok(())
    }

    async fn rotate_server_token(&self, id: &str) -> Result<String, ControlError> {
        let st = self.enter("rotate_server_token", id)?;
        if !st.servers.iter().any(|s| s.id == id) {
            return Err(not_found("server", id));
        }
        Ok(token())
    }

    async fn list_devices(&self, owner: Option<&str>) -> Result<Vec<CpDevice>, ControlError> {
        let st = self.enter("list_devices", owner.unwrap_or(""))?;
        if let Some(o) = owner {
            if !valid_owner(o) {
                return Err(invalid("owner must be 1..64 characters [A-Za-z0-9:_-]"));
            }
        }
        Ok(st
            .devices
            .iter()
            .filter(|d| owner.is_none() || d.owner.as_deref() == owner)
            .cloned()
            .collect())
    }

    async fn create_device(
        &self,
        name: &str,
        owner: Option<&str>,
    ) -> Result<CpIssued, ControlError> {
        let mut st = self.enter("create_device", name)?;
        if !valid_name(name) {
            return Err(invalid("device name must be 1..64 characters"));
        }
        if owner.is_some_and(|o| !valid_owner(o)) {
            return Err(invalid("owner must be 1..64 characters [A-Za-z0-9:_-]"));
        }
        st.next_device += 1;
        let d = CpDevice {
            id: format!("dev-{:04}", st.next_device),
            name: name.trim().to_string(),
            owner: owner.map(str::to_string),
            suspended: false,
            suspend_reason: None,
            created_at: now(),
            revoked_at: None,
            revoke_reason: None,
            last_seen: None,
            rx_bytes: 0,
            tx_bytes: 0,
        };
        st.devices.push(d.clone());
        st.revision += 1;
        Self::log(&mut st, "device.add", &d.id);
        Ok(Self::issue(&mut st, &d))
    }

    async fn reissue_device(&self, id: &str) -> Result<CpIssued, ControlError> {
        let mut st = self.enter("reissue_device", id)?;
        let d = {
            let d = st
                .devices
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or_else(|| not_found("device", id))?;
            d.revoked_at = None;
            d.revoke_reason = None;
            d.clone()
        };
        st.revision += 1;
        Self::log(&mut st, "device.reissue", id);
        Ok(Self::issue(&mut st, &d))
    }

    async fn revoke_device(&self, id: &str, reason: Option<&str>) -> Result<(), ControlError> {
        let mut st = self.enter("revoke_device", id)?;
        let d = st
            .devices
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| not_found("device", id))?;
        if d.revoked_at.is_none() {
            d.revoked_at = Some(now());
            d.revoke_reason = reason.map(str::to_string);
            st.revision += 1;
            Self::log(&mut st, "device.revoke", id);
        }
        st.sessions.retain(|s| s.device_id != id);
        Ok(())
    }

    async fn suspend_device(&self, id: &str, reason: &str) -> Result<(), ControlError> {
        let mut st = self.enter("suspend_device", id)?;
        if reason.chars().count() > 200 {
            return Err(invalid("reason must be at most 200 characters"));
        }
        let d = st
            .devices
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| not_found("device", id))?;
        if d.revoked_at.is_some() {
            return Err(ControlError::Http {
                status: 409,
                message: format!("device '{id}' is revoked"),
            });
        }
        let changed = !d.suspended;
        d.suspended = true;
        d.suspend_reason = Some(reason.to_string()).filter(|r| !r.is_empty());
        if changed {
            st.revision += 1;
            st.sessions.retain(|s| s.device_id != id);
            Self::log(&mut st, "device.suspend", id);
        }
        Ok(())
    }

    async fn resume_device(&self, id: &str) -> Result<(), ControlError> {
        let mut st = self.enter("resume_device", id)?;
        let d = st
            .devices
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or_else(|| not_found("device", id))?;
        if d.revoked_at.is_some() {
            return Err(ControlError::Http {
                status: 409,
                message: format!("device '{id}' is revoked"),
            });
        }
        let changed = d.suspended;
        d.suspended = false;
        d.suspend_reason = None;
        if changed {
            st.revision += 1;
            Self::log(&mut st, "device.resume", id);
        }
        Ok(())
    }

    async fn list_sessions(&self) -> Result<Vec<CpSession>, ControlError> {
        Ok(self.enter("list_sessions", "")?.sessions.clone())
    }

    async fn audit(&self, limit: u32) -> Result<Vec<CpAudit>, ControlError> {
        let st = self.enter("audit", "")?;
        Ok(st
            .audit
            .iter()
            .rev()
            .take(limit.clamp(1, 1000) as usize)
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn device_lifecycle_matches_the_real_api() {
        let cp = FakeControlPlane::new();
        let a = cp.create_device("42:Телефон", Some("tg:42")).await.unwrap();
        a.profile.validate().unwrap();
        assert_eq!(a.profile.device_id, a.device.id);
        assert!(a.link.starts_with("nyqorix://import/"));
        cp.create_device("7:x", Some("tg:7")).await.unwrap();
        assert_eq!(cp.list_devices(Some("tg:42")).await.unwrap().len(), 1);
        assert_eq!(cp.list_devices(None).await.unwrap().len(), 2);
        assert!(cp.create_device(" ", None).await.unwrap_err().status() == Some(400));
        assert!(cp.create_device("x", Some("bad owner")).await.is_err());

        // Suspend / resume are idempotent.
        cp.suspend_device(&a.device.id, "subscription expired")
            .await
            .unwrap();
        cp.suspend_device(&a.device.id, "subscription expired")
            .await
            .unwrap();
        let d = cp.device(&a.device.id).unwrap();
        assert!(d.suspended);
        assert_eq!(d.suspend_reason.as_deref(), Some("subscription expired"));
        cp.resume_device(&a.device.id).await.unwrap();
        cp.resume_device(&a.device.id).await.unwrap();
        assert!(!cp.device(&a.device.id).unwrap().suspended);

        // Revoked → 409 for suspend/resume; reissue un-revokes with new keys.
        cp.revoke_device(&a.device.id, Some("x")).await.unwrap();
        cp.revoke_device(&a.device.id, Some("x")).await.unwrap();
        assert!(cp
            .suspend_device(&a.device.id, "r")
            .await
            .unwrap_err()
            .is_conflict());
        assert!(cp
            .resume_device(&a.device.id)
            .await
            .unwrap_err()
            .is_conflict());
        let b = cp.reissue_device(&a.device.id).await.unwrap();
        assert_ne!(b.profile.wg_private_key, a.profile.wg_private_key);
        assert!(cp.device(&a.device.id).unwrap().revoked_at.is_none());
        assert!(cp.resume_device("nope").await.unwrap_err().is_not_found());
        assert_eq!(cp.issued(), 3);

        // Outage and injected failures.
        cp.set_unavailable(true);
        assert!(matches!(
            cp.status().await.unwrap_err(),
            ControlError::Unreachable(_)
        ));
        cp.set_unavailable(false);
        cp.fail_next(
            "list_devices",
            ControlError::Http {
                status: 500,
                message: "boom".into(),
            },
        );
        assert!(cp.list_devices(None).await.is_err());
        assert!(cp.list_devices(None).await.is_ok());
        assert!(cp
            .ops()
            .contains(&format!("suspend_device:{}", a.device.id)));
    }

    #[tokio::test]
    async fn servers_and_sessions() {
        let cp = FakeControlPlane::new();
        let t = cp
            .add_server(&NewServer {
                id: "ams-1".into(),
                name: "Amsterdam".into(),
                host: "198.51.100.7".into(),
                country: Some("NL".into()),
            })
            .await
            .unwrap();
        assert_eq!(t.len(), 64);
        assert!(cp
            .add_server(&NewServer {
                id: "ams-1".into(),
                name: "x".into(),
                host: "198.51.100.8".into(),
                country: None,
            })
            .await
            .unwrap_err()
            .is_conflict());
        cp.update_server(
            "ams-1",
            &ServerPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(!cp.list_servers().await.unwrap()[1].enabled);
        assert_ne!(cp.rotate_server_token("ams-1").await.unwrap(), t);
        cp.add_session(FAKE_SERVER_ID, "dev-1", 10, 20);
        assert_eq!(cp.status().await.unwrap().sessions, 1);
        cp.edit_server(FAKE_SERVER_ID, |s| {
            s.in_sync = false;
            s.applied_revision = 7;
        });
        cp.edit_server("missing", |s| s.enabled = false);
        let fra = cp.list_servers().await.unwrap().remove(0);
        assert!(!fra.in_sync && fra.applied_revision == 7 && fra.enabled);
        cp.remove_server("ams-1").await.unwrap();
        assert!(cp.remove_server("ams-1").await.unwrap_err().is_not_found());
        assert_eq!(cp.audit(10).await.unwrap()[0].action, "server.add");
    }
}

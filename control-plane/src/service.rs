//! Control plane logic, independent of HTTP.

use std::net::IpAddr;

use anyhow::{bail, Result};
use ipnet::{Ipv4Net, Ipv6Net};
use nyqorix_common::addr::{max_index, v4_host, v6_host};
use nyqorix_common::api::{NodeDevice, NodeState};
use nyqorix_common::keys::{wg_generate_private, wg_public_key};
use nyqorix_common::profile::{
    NqxEndpoint, Policy, Profile, ServerEntry, WgEndpoint, PROFILE_VERSION,
};
use nyqorix_common::{Secret32, TransportKind};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::store::{now, sha256_hex, DeviceRow, NewDevice, ServerRow, Store, SuspendOutcome};

/// Who called the admin API; recorded in the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    /// Admin token (`nyqctl`, the administrator).
    Admin,
    /// Portal token (`portal_token_file`): the Nyqorix portal (bot/website).
    Portal,
}

impl Actor {
    pub fn as_str(self) -> &'static str {
        match self {
            Actor::Admin => "admin",
            Actor::Portal => "portal",
        }
    }
}

/// Failures with a definite meaning for API clients (mapped to HTTP status
/// codes by the admin API).
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
}

/// Settings that the administrator can change at runtime (stored in the DB,
/// defaults from the config file).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    pub dns: Vec<IpAddr>,
    pub allow_experimental: bool,
    pub allowed_transports: Vec<TransportKind>,
}

/// Key material generated for a device; private parts leave the control plane
/// only inside the issued profile.
struct DeviceKeys {
    wg_private: Secret32,
    psk: Secret32,
    nqx_seed: Secret32,
    nqx_pin: String,
    wg_probe: Secret32,
}

pub struct Service {
    pub store: Box<dyn Store>,
    pub cfg: Config,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IssuedProfile {
    pub device: DeviceRow,
    /// Contains private keys — shown once, never stored by the control plane.
    pub profile: Profile,
    pub link: String,
}

pub fn valid_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.len() <= 64 && !t.chars().any(char::is_control)
}

/// Owner label: 1..=64 characters `[A-Za-z0-9:_-]`, e.g. `tg:123456789`.
pub fn valid_owner(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
}

/// Longest suspension reason, in characters.
pub const MAX_SUSPEND_REASON: usize = 200;

/// Suspension reason: 1..=200 characters without control characters.
pub fn valid_suspend_reason(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.chars().count() <= MAX_SUSPEND_REASON && !t.chars().any(char::is_control)
}

pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// 256-bit random token, hex encoded.
pub fn new_token() -> String {
    hex::encode(Secret32::random().expose())
}

impl Service {
    pub fn settings(&self) -> Result<Settings> {
        let d = &self.cfg.profiles;
        Ok(match self.store.get_setting("profile")? {
            Some(json) => serde_json::from_str(&json)?,
            None => Settings {
                dns: d.dns.clone(),
                allow_experimental: d.allow_experimental,
                allowed_transports: d.allowed_transports.clone(),
            },
        })
    }

    pub fn set_settings(&self, actor: Actor, s: &Settings) -> Result<()> {
        if s.dns.is_empty() || s.dns.len() > 4 {
            bail!("dns must list 1..4 resolvers");
        }
        self.store
            .set_setting("profile", &serde_json::to_string(s)?)?;
        self.store.audit(
            actor.as_str(),
            "settings.update",
            None,
            Some(&serde_json::to_string(s)?),
        )?;
        Ok(())
    }

    /// Servers that can appear in profiles: enabled and already reported
    /// their configuration.
    fn usable_servers(&self) -> Result<Vec<ServerRow>> {
        Ok(self
            .store
            .servers()?
            .into_iter()
            .filter(|s| s.enabled && s.info.is_some())
            .collect())
    }

    /// Smallest address space among all servers bounds the device index.
    fn index_limit(&self, servers: &[ServerRow]) -> u32 {
        servers
            .iter()
            .filter_map(|s| s.info.as_ref())
            .map(|i| max_index(i.wg_ipv4, i.wg_ipv6))
            .filter(|&m| m > 0)
            .min()
            .unwrap_or(65_000)
    }

    fn build_profile(
        &self,
        device: &DeviceRow,
        keys: &DeviceKeys,
        servers: &[ServerRow],
    ) -> Result<Profile> {
        let settings = self.settings()?;
        let mut entries = Vec::new();
        for s in servers {
            let Some(info) = &s.info else { continue };
            let wg = match (info.wg_port, info.wg_public_key) {
                (Some(port), Some(public_key)) => Some(WgEndpoint {
                    port,
                    public_key,
                    alt_ports: info.wg_alt_ports.clone(),
                    ipv4: info
                        .wg_ipv4
                        .and_then(|n| v4_host(n, device.addr_index))
                        .map(|a| Ipv4Net::new(a, 32).unwrap()),
                    ipv6: info
                        .wg_ipv6
                        .and_then(|n| v6_host(n, device.addr_index))
                        .map(|a| Ipv6Net::new(a, 128).unwrap()),
                    mtu: info.wg_mtu.unwrap_or(1420),
                    gateway: info
                        .wg_ipv4
                        .and_then(|n| v4_host(n, 1))
                        .map(std::net::IpAddr::V4),
                })
                .filter(|w| w.ipv4.is_some() || w.ipv6.is_some()),
                _ => None,
            };
            let nqx = (!info.nqx_pins.is_empty()
                && (info.nqx_quic_port.is_some() || info.nqx_tls_port.is_some()))
            .then(|| NqxEndpoint {
                quic_port: info.nqx_quic_port,
                tls_port: info.nqx_tls_port,
                pins: info.nqx_pins.clone(),
            });
            if wg.is_none() && nqx.is_none() {
                continue;
            }
            entries.push(ServerEntry {
                id: s.id.clone(),
                name: s.name.clone(),
                country: s.country.clone(),
                host: s.host.clone(),
                egress_ips: info.public_ips.clone(),
                wg,
                nqx,
            });
        }
        if entries.is_empty() {
            bail!("no server is ready: add a server and start its node so it reports its configuration");
        }
        let p = Profile {
            v: PROFILE_VERSION,
            provider: self.cfg.product_name.clone(),
            device_id: device.id.clone(),
            device_name: device.name.clone(),
            issued_at: now() as u64,
            wg_private_key: keys.wg_private.clone(),
            wg_preshared_key: keys.psk.clone(),
            nqx_key_seed: keys.nqx_seed.clone(),
            wg_probe_key: Some(keys.wg_probe.clone()),
            dns: settings.dns,
            servers: entries,
            policy: Policy {
                allowed_transports: settings.allowed_transports,
                allow_experimental: settings.allow_experimental,
            },
        };
        p.validate()?;
        Ok(p)
    }

    fn fresh_keys() -> Result<DeviceKeys> {
        let nqx_seed = Secret32::random();
        let nqx_pin = nqx_transport::Identity::from_seed(nqx_seed.expose(), "nyqorix-device")?
            .pin()
            .to_hex();
        Ok(DeviceKeys {
            wg_private: wg_generate_private(),
            psk: Secret32::random(),
            nqx_seed,
            nqx_pin,
            wg_probe: wg_generate_private(),
        })
    }

    /// Devices, optionally only those with the given owner label.
    pub fn devices(&self, owner: Option<&str>) -> Result<Vec<DeviceRow>> {
        match owner {
            None => self.store.devices(false),
            Some(o) if valid_owner(o) => self.store.devices_by_owner(o),
            Some(_) => Err(ServiceError::Invalid(
                "owner must be 1..64 characters [A-Za-z0-9:_-]".into(),
            )
            .into()),
        }
    }

    pub fn add_device(
        &self,
        actor: Actor,
        name: &str,
        owner: Option<&str>,
    ) -> Result<IssuedProfile> {
        if !valid_name(name) {
            return Err(ServiceError::Invalid(
                "device name must be 1..64 printable characters".into(),
            )
            .into());
        }
        if owner.is_some_and(|o| !valid_owner(o)) {
            return Err(ServiceError::Invalid(
                "owner must be 1..64 characters [A-Za-z0-9:_-]".into(),
            )
            .into());
        }
        let servers = self.usable_servers()?;
        if servers.is_empty() {
            bail!("no server is ready: add a server and start its node so it reports its configuration");
        }
        let keys = Self::fresh_keys()?;
        let id = uuid::Uuid::new_v4().to_string();
        let device = self.store.add_device(
            NewDevice {
                id: id.clone(),
                name: name.trim().into(),
                wg_public_key: wg_public_key(&keys.wg_private),
                wg_psk: keys.psk.clone(),
                nqx_pin: keys.nqx_pin.clone(),
                wg_probe_public_key: Some(wg_public_key(&keys.wg_probe)),
                owner: owner.map(str::to_string),
            },
            self.index_limit(&servers),
            self.cfg.max_devices,
        )?;
        let profile = match self.build_profile(&device, &keys, &servers) {
            Ok(p) => p,
            Err(e) => {
                // Do not leave a device whose keys nobody has.
                let _ = self
                    .store
                    .revoke_device(&id, Some("profile generation failed"));
                let _ = self.store.purge_device(&id);
                return Err(e);
            }
        };
        let detail = match owner {
            Some(o) => format!("{} (owner {o})", name.trim()),
            None => name.trim().to_string(),
        };
        self.store
            .audit(actor.as_str(), "device.add", Some(&id), Some(&detail))?;
        let link = profile.to_link();
        Ok(IssuedProfile {
            device,
            profile,
            link,
        })
    }

    /// New keys for an existing device (lost phone, leaked profile, or to pick
    /// up newly added servers). The old profile stops working.
    pub fn reissue_device(&self, actor: Actor, id: &str) -> Result<IssuedProfile> {
        if self.store.device(id)?.is_none() {
            return Err(ServiceError::NotFound(format!("device '{id}' not found")).into());
        }
        let servers = self.usable_servers()?;
        let keys = Self::fresh_keys()?;
        let device = self.store.rekey_device(
            id,
            wg_public_key(&keys.wg_private),
            keys.psk.clone(),
            &keys.nqx_pin,
            Some(wg_public_key(&keys.wg_probe)),
        )?;
        let profile = self.build_profile(&device, &keys, &servers)?;
        self.store
            .audit(actor.as_str(), "device.reissue", Some(id), None)?;
        let link = profile.to_link();
        Ok(IssuedProfile {
            device,
            profile,
            link,
        })
    }

    pub fn revoke_device(&self, actor: Actor, id: &str, reason: Option<&str>) -> Result<bool> {
        if self.store.device(id)?.is_none() {
            return Err(ServiceError::NotFound(format!("device '{id}' not found")).into());
        }
        let changed = self.store.revoke_device(id, reason)?;
        self.store
            .audit(actor.as_str(), "device.revoke", Some(id), reason)?;
        Ok(changed)
    }

    /// Pauses access (subscription not active). Idempotent; returns whether
    /// the state changed. Revoked devices → [`ServiceError::Conflict`].
    pub fn suspend_device(&self, actor: Actor, id: &str, reason: Option<&str>) -> Result<bool> {
        let reason = reason.map(str::trim).filter(|r| !r.is_empty());
        if reason.is_some_and(|r| !valid_suspend_reason(r)) {
            return Err(ServiceError::Invalid(format!(
                "reason must be at most {MAX_SUSPEND_REASON} characters without control characters"
            ))
            .into());
        }
        self.set_suspended(actor, id, true, reason)
    }

    /// Restores access with the same keys. Idempotent; returns whether the
    /// state changed. Revoked devices → [`ServiceError::Conflict`].
    pub fn resume_device(&self, actor: Actor, id: &str) -> Result<bool> {
        self.set_suspended(actor, id, false, None)
    }

    fn set_suspended(
        &self,
        actor: Actor,
        id: &str,
        suspended: bool,
        reason: Option<&str>,
    ) -> Result<bool> {
        let (action, verb) = if suspended {
            ("device.suspend", "suspended")
        } else {
            ("device.resume", "resumed")
        };
        let changed = match self.store.set_suspended(id, suspended, reason)? {
            SuspendOutcome::Changed => true,
            SuspendOutcome::Unchanged => false,
            SuspendOutcome::NotFound => {
                return Err(ServiceError::NotFound(format!("device '{id}' not found")).into())
            }
            SuspendOutcome::Revoked => {
                return Err(ServiceError::Conflict(format!(
                    "device '{id}' is revoked and cannot be {verb}"
                ))
                .into())
            }
        };
        // Repeated calls are audited too (who asked, and when), but marked.
        let detail = match (reason, changed) {
            (Some(r), true) => r.to_string(),
            (Some(r), false) => format!("{r} (already {verb})"),
            (None, true) => String::new(),
            (None, false) => format!("already {verb}"),
        };
        self.store.audit(
            actor.as_str(),
            action,
            Some(id),
            (!detail.is_empty()).then_some(detail.as_str()),
        )?;
        Ok(changed)
    }

    pub fn add_server(
        &self,
        actor: Actor,
        id: &str,
        name: &str,
        host: &str,
        country: Option<&str>,
    ) -> Result<String> {
        if !valid_id(id) {
            bail!("server id must be 1..64 characters [A-Za-z0-9_-]");
        }
        if !valid_name(name) {
            bail!("server name must be 1..64 printable characters");
        }
        if !nyqorix_common::profile::valid_host(host) {
            bail!("host must be an IP address or a DNS name");
        }
        if let Some(c) = country {
            if c.len() != 2 || !c.chars().all(|c| c.is_ascii_uppercase()) {
                bail!("country must be an ISO 3166 alpha-2 code like DE");
            }
        }
        let token = new_token();
        self.store
            .add_server(id, name, host, country, &sha256_hex(&token))?;
        self.store
            .audit(actor.as_str(), "server.add", Some(id), Some(host))?;
        Ok(token)
    }

    pub fn rotate_server_token(&self, actor: Actor, id: &str) -> Result<String> {
        let token = new_token();
        self.store.set_server_token(id, &sha256_hex(&token))?;
        self.store
            .audit(actor.as_str(), "server.rotate_token", Some(id), None)?;
        Ok(token)
    }

    /// Desired state for a node. A disabled server gets an empty device list.
    pub fn node_state(&self, server: &ServerRow) -> Result<NodeState> {
        let revision = self.store.revision()?;
        let devices = if server.enabled {
            self.store
                .devices(true)?
                .into_iter()
                .filter_map(|d| {
                    let revoked = d.revoked_at.is_some();
                    // `suspended` only for devices that are not revoked;
                    // `revoked` is also set for suspended devices so that
                    // nodes older than the `suspended` field fail closed.
                    let suspended = d.suspended && !revoked;
                    Some(NodeDevice {
                        id: d.id,
                        name: d.name,
                        addr_index: d.addr_index,
                        wg_public_key: d.wg_public_key,
                        wg_preshared_key: d.wg_psk?,
                        nqx_pin: d.nqx_pin,
                        wg_probe_public_key: d.wg_probe_public_key,
                        revoked: revoked || suspended,
                        suspended,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(NodeState {
            revision,
            server_id: server.id.clone(),
            devices,
        })
    }
}

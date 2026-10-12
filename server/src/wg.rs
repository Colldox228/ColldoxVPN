//! WireGuard interface management through the standard `wg` and `ip` tools.
//! Commands are executed without a shell; keys go through stdin or files.

use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use nyqorix_common::{Key32, Secret32};
use tracing::{debug, info};

use crate::config::{Config, InterfaceMode};

pub fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd)
        .args(args)
        .output()
        .with_context(|| format!("running {cmd}"))?;
    if !out.status.success() {
        bail!(
            "{cmd} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerSpec {
    pub public_key: Key32,
    pub psk: Secret32,
    /// Sorted, e.g. ["10.66.0.5/32", "fd42:…::5/128"].
    pub allowed_ips: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerStatus {
    pub public_key: String,
    pub psk: String,
    pub endpoint: Option<String>,
    pub allowed_ips: Vec<String>,
    pub latest_handshake: u64,
    pub rx: u64,
    pub tx: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Op {
    Set(PeerSpec),
    Remove(String),
}

/// Parses `wg show <if> dump` (peer lines only).
pub fn parse_dump(text: &str) -> Vec<PeerStatus> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 8 {
                return None;
            }
            let mut allowed: Vec<String> = if f[3] == "(none)" {
                vec![]
            } else {
                f[3].split(',').map(|s| s.trim().to_string()).collect()
            };
            allowed.sort();
            Some(PeerStatus {
                public_key: f[0].to_string(),
                psk: f[1].to_string(),
                endpoint: (f[2] != "(none)").then(|| f[2].to_string()),
                allowed_ips: allowed,
                latest_handshake: f[4].parse().unwrap_or(0),
                rx: f[5].parse().unwrap_or(0),
                tx: f[6].parse().unwrap_or(0),
            })
        })
        .collect()
}

/// Minimal set of changes turning `current` into `desired`.
pub fn plan(current: &[PeerStatus], desired: &[PeerSpec]) -> Vec<Op> {
    let cur: HashMap<&str, &PeerStatus> =
        current.iter().map(|p| (p.public_key.as_str(), p)).collect();
    let mut ops = Vec::new();
    let mut wanted = std::collections::HashSet::new();
    for d in desired {
        let pk = d.public_key.to_base64();
        let up_to_date = cur
            .get(pk.as_str())
            .is_some_and(|c| c.psk == d.psk.to_base64() && c.allowed_ips == d.allowed_ips);
        if !up_to_date {
            ops.push(Op::Set(d.clone()));
        }
        wanted.insert(pk);
    }
    for c in current {
        if !wanted.contains(&c.public_key) {
            ops.push(Op::Remove(c.public_key.clone()));
        }
    }
    ops
}

pub struct Wg {
    pub iface: String,
}

impl Wg {
    pub fn exists(&self) -> bool {
        Command::new("ip")
            .args(["link", "show", "dev", &self.iface])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Creates (mode = create) and configures the interface: key, port,
    /// gateway addresses, MTU, up. Idempotent.
    pub fn ensure(&self, cfg: &Config, private_key_file: &std::path::Path) -> Result<()> {
        let w = &cfg.wireguard;
        if !self.exists() {
            match w.mode {
                InterfaceMode::Create => {
                    run(
                        "ip",
                        &["link", "add", "dev", &self.iface, "type", "wireguard"],
                    )
                    .context(
                        "creating WireGuard interface (is the wireguard kernel module available?)",
                    )?;
                    info!(iface = %self.iface, "created WireGuard interface");
                }
                InterfaceMode::Existing => bail!(
                    "WireGuard interface {} does not exist (mode = existing)",
                    self.iface
                ),
            }
        }
        let key = private_key_file.to_string_lossy().to_string();
        let port = w.listen_port.to_string();
        run(
            "wg",
            &[
                "set",
                &self.iface,
                "listen-port",
                &port,
                "private-key",
                &key,
            ],
        )?;
        let gw4 = format!("{}/{}", cfg.wg_gateway_v4(), w.ipv4.prefix_len());
        run(
            "ip",
            &["-4", "address", "replace", &gw4, "dev", &self.iface],
        )?;
        if let (Some(gw6), Some(net6)) = (cfg.wg_gateway_v6(), w.ipv6) {
            let a = format!("{gw6}/{}", net6.prefix_len());
            run("ip", &["-6", "address", "replace", &a, "dev", &self.iface])?;
        }
        run(
            "ip",
            &[
                "link",
                "set",
                "dev",
                &self.iface,
                "mtu",
                &w.mtu.to_string(),
                "up",
            ],
        )?;
        Ok(())
    }

    pub fn dump(&self) -> Result<Vec<PeerStatus>> {
        Ok(parse_dump(&run("wg", &["show", &self.iface, "dump"])?))
    }

    /// Applies the desired peer set. Returns (set, removed).
    pub fn apply(&self, desired: &[PeerSpec]) -> Result<(usize, usize)> {
        let ops = plan(&self.dump()?, desired);
        let (mut set, mut removed) = (0, 0);
        for op in ops {
            match op {
                Op::Set(p) => {
                    let pk = p.public_key.to_base64();
                    let allowed = p.allowed_ips.join(",");
                    let mut child = Command::new("wg")
                        .args([
                            "set",
                            &self.iface,
                            "peer",
                            &pk,
                            "preshared-key",
                            "/dev/stdin",
                            "allowed-ips",
                            &allowed,
                        ])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::piped())
                        .spawn()
                        .context("running wg set")?;
                    {
                        let psk = zeroize::Zeroizing::new(p.psk.to_base64());
                        let mut stdin = child.stdin.take().expect("piped");
                        stdin.write_all(psk.as_bytes())?;
                    }
                    let out = child.wait_with_output()?;
                    if !out.status.success() {
                        bail!(
                            "wg set peer: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        );
                    }
                    debug!(peer = %&pk[..8], "peer configured");
                    set += 1;
                }
                Op::Remove(pk) => {
                    run("wg", &["set", &self.iface, "peer", &pk, "remove"])?;
                    debug!(peer = %&pk[..8.min(pk.len())], "peer removed");
                    removed += 1;
                }
            }
        }
        Ok((set, removed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(b: u8) -> Key32 {
        Key32([b; 32])
    }

    #[test]
    fn dump_parsing() {
        let text = "PRIV\tPUB\t51820\toff\n\
                    AAAA\tPSK1\t198.51.100.4:40000\t10.66.0.2/32,fd00::2/128\t1760000000\t1000\t2000\t25\n\
                    BBBB\t(none)\t(none)\t(none)\t0\t0\t0\toff\n";
        let p = parse_dump(text);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].allowed_ips, vec!["10.66.0.2/32", "fd00::2/128"]);
        assert_eq!(p[0].endpoint.as_deref(), Some("198.51.100.4:40000"));
        assert_eq!(p[0].rx, 1000);
        assert!(p[1].allowed_ips.is_empty() && p[1].endpoint.is_none());
    }

    #[test]
    fn plan_adds_updates_and_removes() {
        let psk = Secret32::new([9; 32]);
        let a = PeerSpec {
            public_key: key(1),
            psk: psk.clone(),
            allowed_ips: vec!["10.66.0.2/32".into()],
        };
        let b = PeerSpec {
            public_key: key(2),
            psk: psk.clone(),
            allowed_ips: vec!["10.66.0.3/32".into()],
        };
        let current = vec![
            PeerStatus {
                public_key: key(1).to_base64(),
                psk: psk.to_base64(),
                endpoint: None,
                allowed_ips: vec!["10.66.0.2/32".into()],
                latest_handshake: 0,
                rx: 0,
                tx: 0,
            },
            PeerStatus {
                public_key: key(3).to_base64(),
                psk: psk.to_base64(),
                endpoint: None,
                allowed_ips: vec![],
                latest_handshake: 0,
                rx: 0,
                tx: 0,
            },
        ];
        let ops = plan(&current, &[a.clone(), b.clone()]);
        assert_eq!(ops, vec![Op::Set(b), Op::Remove(key(3).to_base64())]);
        // Changed PSK → update.
        let a2 = PeerSpec {
            psk: Secret32::new([7; 32]),
            ..a
        };
        assert_eq!(
            plan(&current[..1], std::slice::from_ref(&a2)),
            vec![Op::Set(a2)]
        );
        // Already converged → nothing.
        let a3 = PeerSpec {
            public_key: key(1),
            psk,
            allowed_ips: vec!["10.66.0.2/32".into()],
        };
        assert!(plan(&current[..1], &[a3]).is_empty());
    }
}

//! Route management via `ip` (arguments passed as an array, never a shell).
//! Every change is undone when the guard is dropped.

use std::net::IpAddr;
use std::process::Command;

use anyhow::{bail, Context, Result};
use tracing::{debug, warn};

pub fn ip(args: &[&str]) -> Result<String> {
    let out = Command::new("ip")
        .args(args)
        .output()
        .context("running ip")?;
    if !out.status.success() {
        bail!(
            "ip {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Current route to `dst`: (gateway, device, source address).
pub fn route_to(dst: IpAddr) -> Option<(Option<String>, String, Option<String>)> {
    let fam = if dst.is_ipv4() { "-4" } else { "-6" };
    let out = ip(&[fam, "route", "get", &dst.to_string()]).ok()?;
    let words: Vec<&str> = out.split_whitespace().collect();
    let after = |k: &str| {
        words
            .iter()
            .position(|w| *w == k)
            .and_then(|i| words.get(i + 1))
            .map(|s| s.to_string())
    };
    Some((after("via"), after("dev")?, after("src")))
}

#[derive(Default)]
pub struct RouteGuard {
    undo: Vec<Vec<String>>,
}

impl RouteGuard {
    /// `ip <fam> route replace <spec…>`; removed again on drop.
    pub fn add(&mut self, fam: &str, spec: &[String]) -> Result<()> {
        let mut add: Vec<&str> = vec![fam, "route", "replace"];
        add.extend(spec.iter().map(String::as_str));
        ip(&add)?;
        let mut del = vec![fam.to_string(), "route".into(), "del".into()];
        del.extend(spec.iter().cloned());
        debug!(route = %spec.join(" "), "route added");
        self.undo.push(del);
        Ok(())
    }

    /// Full tunnel for the families the tunnel carries; IPv6 is blackholed when
    /// the tunnel has none, so it cannot bypass the VPN.
    pub fn full_tunnel(
        &mut self,
        dev: &str,
        server: IpAddr,
        has_v4: bool,
        has_v6: bool,
    ) -> Result<()> {
        // Keep the encrypted traffic to the server on the physical path.
        if let Some((via, odev, _)) = route_to(server) {
            if odev != dev {
                let fam = if server.is_ipv4() { "-4" } else { "-6" };
                let host = if server.is_ipv4() {
                    format!("{server}/32")
                } else {
                    format!("{server}/128")
                };
                let mut spec = vec![host];
                if let Some(v) = via {
                    spec.extend(["via".into(), v]);
                }
                spec.extend(["dev".into(), odev]);
                self.add(fam, &spec)?;
            }
        }
        if has_v4 {
            for half in ["0.0.0.0/1", "128.0.0.0/1"] {
                self.add("-4", &[half.into(), "dev".into(), dev.into()])?;
            }
        }
        for half in ["::/1", "8000::/1"] {
            if has_v6 {
                self.add("-6", &[half.into(), "dev".into(), dev.into()])?;
            } else if let Err(e) = self.add("-6", &["unreachable".into(), half.into()]) {
                warn!(error = %e, "could not block IPv6 (no IPv6 on this host?)");
            }
        }
        Ok(())
    }

    pub fn cleanup(&mut self) {
        while let Some(del) = self.undo.pop() {
            let args: Vec<&str> = del.iter().map(String::as_str).collect();
            if let Err(e) = ip(&args) {
                debug!(error = %e, "route cleanup");
            }
        }
    }
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

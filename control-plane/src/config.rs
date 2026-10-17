//! Control plane configuration (`/etc/nyqorix/control.toml`).

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use nyqorix_common::TransportKind;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_product")]
    pub product_name: String,
    #[serde(default = "default_db")]
    pub database: PathBuf,
    /// Administrative API. Keep on localhost; reach it through `ssh -L`.
    #[serde(default = "default_admin")]
    pub admin_listen: SocketAddr,
    /// API for nodes (pull state, push reports).
    #[serde(default = "default_node")]
    pub node_listen: SocketAddr,
    #[serde(default = "default_admin_token")]
    pub admin_token_file: PathBuf,
    /// Optional second admin-API token for the Nyqorix portal (Telegram bot
    /// and website), e.g.:
    ///
    /// ```toml
    /// portal_token_file = "/etc/nyqorix/portal.token"
    /// ```
    ///
    /// (The portal runs as another user and reads the same token from its
    /// own 0600 copy; `deploy/install.sh --portal` writes both files and
    /// `deploy/portal-token.sh` rotates them together.)
    ///
    /// `nyqorix-control init` creates the file if it is missing (256-bit
    /// random token, mode 0600, like `admin_token_file`). The API accepts it
    /// with the same rights and the same brute-force lockout as the admin
    /// token, but the audit log records its actions as `portal` (the admin
    /// token's as `admin`). To revoke only the portal's access: delete the
    /// file, run `init` (new token), restart the service and give the portal
    /// the new token. Not set (default) — only the admin token works.
    #[serde(default)]
    pub portal_token_file: Option<PathBuf>,
    #[serde(default)]
    pub profiles: ProfileDefaults,
    #[serde(default = "default_max_devices")]
    pub max_devices: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDefaults {
    #[serde(default = "default_dns")]
    pub dns: Vec<IpAddr>,
    #[serde(default)]
    pub allow_experimental: bool,
    #[serde(default)]
    pub allowed_transports: Vec<TransportKind>,
}

impl Default for ProfileDefaults {
    fn default() -> Self {
        Self {
            dns: default_dns(),
            allow_experimental: false,
            allowed_transports: vec![],
        }
    }
}

fn default_product() -> String {
    nyqorix_common::DEFAULT_PRODUCT_NAME.into()
}
fn default_db() -> PathBuf {
    "/var/lib/nyqorix/control.db".into()
}
fn default_admin() -> SocketAddr {
    "127.0.0.1:7800".parse().unwrap()
}
fn default_node() -> SocketAddr {
    "127.0.0.1:7801".parse().unwrap()
}
fn default_admin_token() -> PathBuf {
    "/etc/nyqorix/admin.token".into()
}
fn default_dns() -> Vec<IpAddr> {
    vec![
        "1.1.1.1".parse().unwrap(),
        "9.9.9.9".parse().unwrap(),
        "2606:4700:4700::1111".parse().unwrap(),
    ]
}
fn default_max_devices() -> u32 {
    10_000
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let c: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        if self.product_name.is_empty() || self.product_name.len() > 64 {
            bail!("product_name must be 1..64 characters");
        }
        if self.profiles.dns.is_empty() || self.profiles.dns.len() > 4 {
            bail!("profiles.dns must list 1..4 resolvers");
        }
        if self.portal_token_file.as_ref() == Some(&self.admin_token_file) {
            bail!("portal_token_file must differ from admin_token_file");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_token_file_is_optional() {
        let c: Config = toml::from_str("").unwrap();
        c.validate().unwrap();
        assert!(c.portal_token_file.is_none());
        let c: Config =
            toml::from_str("portal_token_file = \"/etc/nyqorix/portal/control.token\"").unwrap();
        c.validate().unwrap();
        assert_eq!(
            c.portal_token_file.as_deref(),
            Some(Path::new("/etc/nyqorix/portal/control.token"))
        );
        let c: Config =
            toml::from_str("admin_token_file = \"/etc/t\"\nportal_token_file = \"/etc/t\"")
                .unwrap();
        assert!(
            c.validate().is_err(),
            "the two tokens must be different files"
        );
    }
}

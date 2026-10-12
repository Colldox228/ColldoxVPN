//! Node key files. Private keys live in `key_dir` (0700) as 0600 files and are
//! never logged. Loading refuses files readable by group/others.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use aether_common::keys::{wg_generate_private, wg_public_key};
use aether_common::{Key32, Secret32};
use anyhow::{bail, Context, Result};

pub struct NodeKeys {
    pub wg_private: Secret32,
    pub wg_private_path: PathBuf,
    pub avp_seed: Secret32,
}

impl NodeKeys {
    pub fn wg_public(&self) -> Key32 {
        wg_public_key(&self.wg_private)
    }
}

fn read_secret(path: &Path) -> Result<Secret32> {
    let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "{} is accessible by other users; run: chmod 600 {}",
            path.display(),
            path.display()
        );
    }
    let text = zeroize::Zeroizing::new(fs::read_to_string(path)?);
    Secret32::from_base64(&text)
        .with_context(|| format!("{} does not contain a base64 32-byte key", path.display()))
}

fn write_new_secret(path: &Path, s: &Secret32) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    let b64 = zeroize::Zeroizing::new(s.to_base64());
    f.write_all(b64.as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    Ok(())
}

/// Loads keys; with `create = true`, generates missing ones (never overwrites).
pub fn load(dir: &Path, create: bool) -> Result<NodeKeys> {
    if create && !dir.exists() {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let wg_path = dir.join("wg.key");
    let avp_path = dir.join("avp.key");
    if create && !wg_path.exists() {
        write_new_secret(&wg_path, &wg_generate_private())?;
    }
    if create && !avp_path.exists() {
        write_new_secret(&avp_path, &Secret32::random())?;
    }
    Ok(NodeKeys {
        wg_private: read_secret(&wg_path)?,
        wg_private_path: wg_path,
        avp_seed: read_secret(&avp_path)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_once_and_enforces_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let kd = dir.path().join("keys");
        let a = load(&kd, true).unwrap();
        let b = load(&kd, true).unwrap();
        assert_eq!(a.wg_private, b.wg_private, "never regenerated");
        assert_eq!(
            fs::metadata(kd.join("wg.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        fs::set_permissions(kd.join("avp.key"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&kd, false).is_err(), "world-readable key is refused");
    }
}

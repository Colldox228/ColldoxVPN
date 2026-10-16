//! `nyqorix-control init`: database and token files (admin, optional portal).

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn init(config: &std::path::Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_nyqorix-control"))
        .args(["--config", config.to_str().unwrap(), "init"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn token(path: &std::path::Path) -> String {
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{}", path.display());
    let t = std::fs::read_to_string(path).unwrap().trim().to_string();
    assert_eq!(t.len(), 64, "256-bit hex token");
    assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
    t
}

#[test]
fn init_creates_admin_and_portal_tokens_once() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let cfg = d.join("control.toml");
    let (admin, portal) = (d.join("admin.token"), d.join("portal/control.token"));
    std::fs::write(
        &cfg,
        format!(
            "database = \"{}\"\nadmin_token_file = \"{}\"\nportal_token_file = \"{}\"\n",
            d.join("control.db").display(),
            admin.display(),
            portal.display()
        ),
    )
    .unwrap();
    let out = init(&cfg);
    assert!(out.contains("admin token created"), "{out}");
    assert!(out.contains("portal token created"), "{out}");
    let (a, p) = (token(&admin), token(&portal));
    assert_ne!(a, p, "independent tokens");
    // Idempotent: existing tokens are kept.
    let out = init(&cfg);
    assert!(out.contains("portal token already exists"), "{out}");
    assert_eq!((token(&admin), token(&portal)), (a.clone(), p.clone()));
    // Revoking the portal's access = new portal token; the admin one stays.
    std::fs::remove_file(&portal).unwrap();
    init(&cfg);
    assert_ne!(token(&portal), p);
    assert_eq!(token(&admin), a);
}

#[test]
fn init_without_portal_token_file_creates_only_admin_token() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let cfg = d.join("control.toml");
    std::fs::write(
        &cfg,
        format!(
            "database = \"{}\"\nadmin_token_file = \"{}\"\n",
            d.join("control.db").display(),
            d.join("admin.token").display()
        ),
    )
    .unwrap();
    let out = init(&cfg);
    assert!(!out.contains("portal"), "{out}");
    token(&d.join("admin.token"));
}

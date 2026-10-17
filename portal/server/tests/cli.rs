//! The `nyqorix-portal` binary: command line, offline commands, start-up and
//! SIGTERM.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use nyqorix_portal_core::testing::{write_secret_files, MockTelegram, MOCK_BOT_TOKEN};
use nyqorix_portal_core::PortalConfig;

const BIN: &str = env!("CARGO_BIN_EXE_nyqorix-portal");

fn portal(config: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("--config")
        .arg(config)
        .args(args)
        .env("RUST_LOG", "info")
        .output()
        .expect("binary runs")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// A local-only configuration in `dir` (secret files written, mode 0600).
fn setup(dir: &Path, port: u16, tg_api: &str) -> std::path::PathBuf {
    let path = dir.join("portal.toml");
    std::fs::write(
        &path,
        format!(
            "listen = \"127.0.0.1:{port}\"\ndatabase = \"{d}/db/portal.db\"\ndata_dir = \"{d}\"\n\n\
             [control]\nurl = \"http://127.0.0.1:9\"\ntoken_file = \"{d}/control.token\"\n\n\
             [telegram]\ntoken_file = \"{d}/bot.token\"\napi_base = \"{tg_api}\"\nowners = [100]\n",
            d = dir.display()
        ),
    )
    .unwrap();
    write_secret_files(&PortalConfig::load(&path).unwrap()).unwrap();
    path
}

#[test]
fn offline_commands() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = setup(dir.path(), 18_090, "http://127.0.0.1:9");

    let o = portal(&cfg, &["check-config"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("конфигурация в порядке"));
    assert!(out(&o).contains("только локально"));
    assert!(!out(&o).contains(MOCK_BOT_TOKEN) && !err(&o).contains(MOCK_BOT_TOKEN));

    // A secret file others can read is refused, without printing it.
    use std::os::unix::fs::PermissionsExt;
    let tok = dir.path().join("bot.token");
    std::fs::set_permissions(&tok, std::fs::Permissions::from_mode(0o644)).unwrap();
    let o = portal(&cfg, &["check-config"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("chmod 600"), "{}", err(&o));
    assert!(!err(&o).contains(MOCK_BOT_TOKEN));
    std::fs::set_permissions(&tok, std::fs::Permissions::from_mode(0o600)).unwrap();

    // init: database (directory created) + the owner registered; idempotent.
    let o = portal(&cfg, &["init"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).contains("владелец 100 зарегистрирован"),
        "{}",
        out(&o)
    );
    assert!(dir.path().join("db/portal.db").exists());
    let o = portal(&cfg, &["init"]);
    assert!(o.status.success());
    assert!(!out(&o).contains("зарегистрирован"));

    // Admin link for the owner; refused for an unknown user.
    let o = portal(&cfg, &["login-link", "--admin", "100"]);
    assert!(o.status.success(), "{}", err(&o));
    let url = out(&o).trim().to_string();
    assert!(
        url.starts_with("http://127.0.0.1:18090/auth/link?t="),
        "{url}"
    );
    assert!(err(&o).contains("ssh -L 18090:127.0.0.1:18090"));
    let o = portal(&cfg, &["login-link", "--admin", "555"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("не найден"), "{}", err(&o));

    // add-owner edits the configuration (mode kept) and registers the owner.
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o640)).unwrap();
    let o = portal(&cfg, &["add-owner", "777"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(
        PortalConfig::load(&cfg).unwrap().telegram.owners,
        vec![100, 777]
    );
    assert_eq!(
        std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o640
    );
    let o = portal(&cfg, &["login-link", "--admin", "777"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = portal(&cfg, &["add-owner", "777"]);
    assert!(out(&o).contains("уже владелец"));
    let o = portal(&cfg, &["add-owner", "-5"]);
    assert!(!o.status.success());

    // init --owner adds to the configuration too.
    let o = portal(&cfg, &["init", "--owner", "888"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("владелец 888 добавлен"));
    assert_eq!(
        PortalConfig::load(&cfg).unwrap().telegram.owners,
        vec![100, 777, 888]
    );

    // A broken configuration is reported with the file name.
    std::fs::write(dir.path().join("bad.toml"), "listen = 5\n").unwrap();
    let o = portal(&dir.path().join("bad.toml"), &["check-config"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("bad.toml"), "{}", err(&o));
}

#[test]
fn run_serves_and_stops_on_sigterm() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tg = rt.block_on(MockTelegram::start());
    let dir = tempfile::tempdir().unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let cfg = setup(dir.path(), port, &tg.api_base());
    let mut child = Command::new(BIN)
        .arg("--config")
        .arg(&cfg)
        .arg("run")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Up: /healthz answers.
    let start = Instant::now();
    let mut up = false;
    while start.elapsed() < Duration::from_secs(20) {
        if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            use std::io::{Read, Write};
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let _ = s.write_all(
                b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            );
            let mut buf = String::new();
            let _ = s.read_to_string(&mut buf);
            if buf.starts_with("HTTP/1.1 200") && buf.contains("ok") {
                up = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(up, "portal answers /healthz");
    assert!(tg.call_count("getMe") >= 1);

    // SIGTERM → clean exit.
    let k = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(k.success());
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "stops within the grace period"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut stderr = String::new();
    use std::io::Read;
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "exit {status:?}: {stderr}");
    assert!(stderr.contains("portal running"), "{stderr}");
    assert!(stderr.contains("portal stopped"), "{stderr}");
    assert!(!stderr.contains(MOCK_BOT_TOKEN), "no token in logs");
    assert!(!stderr.contains("AAMockToken"), "no token in logs");
    drop(rt);
}

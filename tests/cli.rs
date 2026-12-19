use std::process::Command;

#[test]
fn keygen_prints_key_and_matching_snippet() {
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["keygen", "--name", "claude-ai", "--access", "write"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let key = text
        .split_whitespace()
        .find(|w| w.starts_with(stalwart_mcp::keys::PREFIX))
        .expect("key in output");
    let hex: String = stalwart_mcp::keys::hash(key)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(text.contains("[[keys]]"), "{text}");
    assert!(text.contains("name = \"claude-ai\""), "{text}");
    assert!(text.contains(&format!("sha256 = \"{hex}\"")), "{text}");
    assert!(text.contains("access = \"write\""), "{text}");
}

fn keygen(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .arg("keygen")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn keygen_prints_mail_level_when_given() {
    let with = keygen(&["--name", "m", "--access", "read", "--mail", "read"]);
    assert!(
        with.contains("access = \"read\"\nmail = \"read\""),
        "{with}"
    );
    let without = keygen(&["--name", "m", "--access", "read"]);
    assert!(!without.contains("mail"), "{without}");
    let none = keygen(&["--name", "m", "--access", "read", "--mail", "none"]);
    assert!(none.contains("mail = \"none\""), "{none}");
}

#[test]
fn keygen_accepts_every_mail_level() {
    for level in ["none", "read", "write", "send"] {
        let text = keygen(&["--name", "m", "--access", "read", "--mail", level]);
        assert!(text.contains(&format!("mail = \"{level}\"")), "{text}");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args([
            "keygen", "--name", "m", "--access", "read", "--mail", "admin",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "an unknown level is refused");
}

#[test]
fn keygen_snippet_with_mail_is_a_valid_key_entry() {
    let text = keygen(&["--name", "m", "--access", "read", "--mail", "read"]);
    let snippet = &text[text.find("[[keys]]").unwrap()..];
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pw"), "x").unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "default_timezone = \"UTC\"\n[stalwart]\nurl = \"https://mail.example.com\"\n\
             username = \"a@example.com\"\npassword_file = \"pw\"\n{snippet}"
        ),
    )
    .unwrap();
    let cfg = stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
    assert_eq!(cfg.keys[0].mail, stalwart_mcp::config::MailAccess::Read);
}

#[test]
fn example_config_shows_a_mail_key() {
    let example = std::fs::read_to_string("examples/config.toml").unwrap();
    assert!(example.contains("# mail = \"read\""), "{example}");
}

/// The commented `[mail]` table of the example is one the server accepts.
#[test]
fn example_config_mail_table_loads_when_uncommented() {
    let example = std::fs::read_to_string("examples/config.toml").unwrap();
    let mut in_table = false;
    let uncommented: Vec<&str> = example
        .lines()
        .map(|line| {
            in_table = (in_table || line == "# [mail]") && !line.is_empty();
            match line.strip_prefix("# ") {
                Some(rest) if in_table => rest,
                _ => line,
            }
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("stalwart-app-password"), "x").unwrap();
    std::fs::write(dir.path().join("config.toml"), uncommented.join("\n")).unwrap();
    let cfg = stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
    assert_eq!(cfg.mail.authserv_id.as_deref(), Some("mail.example.com"));
    assert_eq!(cfg.mail.send_limit_per_day, 20);
    assert_eq!(
        cfg.mail.send_allowed_recipients.as_ref().map(Vec::len),
        Some(2)
    );
}

#[test]
fn keygen_requires_access() {
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["keygen", "--name", "claude-ai"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn example_config_loads() {
    let dir = tempfile::tempdir().unwrap();
    let example = std::fs::read_to_string("examples/config.toml").unwrap();
    std::fs::write(dir.path().join("config.toml"), &example).unwrap();
    std::fs::write(dir.path().join("stalwart-app-password"), "x\n").unwrap();
    stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
}

#[test]
fn serve_starts_and_requires_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(dir.path().join("pw"), "x").unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "listen = \"127.0.0.1:{port}\"\ndefault_timezone = \"UTC\"\n[stalwart]\n\
             url = \"https://mail.example.com\"\nusername = \"a@example.com\"\npassword_file = \"pw\"\n\
             [[keys]]\nname = \"c\"\nsha256 = \"{}\"\naccess = \"read\"\n",
            "0".repeat(64)
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["serve", "--config"])
        .arg(dir.path().join("config.toml"))
        .spawn()
        .unwrap();
    let mut status = None;
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            use std::io::{Read, Write};
            s.write_all(b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            let mut buf = String::new();
            s.read_to_string(&mut buf).unwrap();
            status = buf.split_whitespace().nth(1).map(str::to_string);
            break;
        }
    }
    child.kill().unwrap();
    let _ = child.wait();
    assert_eq!(status.as_deref(), Some("401"));
}

#[test]
fn serve_refuses_bad_config_without_printing_secrets() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pw"), "very-secret-pw").unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        "default_timezone = \"UTC\"\n[stalwart]\nurl = \"http://mail.example.com\"\n\
         username = \"a@example.com\"\npassword_file = \"pw\"\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["serve", "--config"])
        .arg(dir.path().join("config.toml"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("https"), "{err}");
    assert!(!err.contains("very-secret-pw"));
}

/// Starts the server and sends SIGTERM the moment its port accepts a
/// connection; returns how it exited.
fn sigterm_at_startup() -> std::process::ExitStatus {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(dir.path().join("pw"), "x").unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "listen = \"127.0.0.1:{port}\"\ndefault_timezone = \"UTC\"\n[stalwart]\n\
             url = \"https://mail.example.com\"\nusername = \"a@example.com\"\npassword_file = \"pw\"\n\
             [[keys]]\nname = \"c\"\nsha256 = \"{}\"\naccess = \"read\"\n",
            "0".repeat(64)
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["serve", "--config"])
        .arg(dir.path().join("config.toml"))
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Poll without pause: the signal should arrive right after the bind.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(std::time::Instant::now() < deadline, "did not start");
        std::thread::yield_now();
    }
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    for _ in 0..500 {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = child.kill();
    panic!("did not stop on SIGTERM")
}

/// A SIGTERM at any time after the port is open stops the server cleanly:
/// the handler is in place before the listener is.
#[test]
fn serve_stops_cleanly_on_sigterm() {
    for round in 0..20 {
        let status = sigterm_at_startup();
        assert!(status.success(), "round {round}: {status:?}");
    }
}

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
    assert!(
        text.contains("calendar = \"write\"\ntasks = \"write\""),
        "{text}"
    );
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
        with.contains("calendar = \"read\"\ntasks = \"read\"\nmail = \"read\""),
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

/// The `[[keys]]` entry `keygen` printed, loaded as part of a configuration.
fn loaded(text: &str) -> stalwart_mcp::config::KeyConfig {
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
    cfg.keys[0].clone()
}

#[test]
fn keygen_tasks_only_prints_no_calendar_line() {
    use stalwart_mcp::config::Level;
    let text = keygen(&["--name", "t", "--tasks", "write"]);
    assert!(text.contains("tasks = \"write\""), "{text}");
    assert!(!text.contains("calendar"), "{text}");
    assert!(!text.contains("access"), "{text}");
    let key = loaded(&text);
    assert_eq!((key.calendar, key.tasks), (Level::None, Level::Write));
}

#[test]
fn keygen_access_prints_both_resolved_levels() {
    use stalwart_mcp::config::Level;
    let text = keygen(&["--name", "a", "--access", "read"]);
    assert!(text.contains("calendar = \"read\""), "{text}");
    assert!(text.contains("tasks = \"read\""), "{text}");
    assert!(!text.contains("access = "), "{text}");
    let key = loaded(&text);
    assert_eq!((key.calendar, key.tasks), (Level::Read, Level::Read));
}

#[test]
fn keygen_explicit_level_overrides_access() {
    use stalwart_mcp::config::Level;
    let text = keygen(&["--name", "a", "--access", "write", "--calendar", "none"]);
    assert!(!text.contains("calendar"), "{text}");
    let key = loaded(&text);
    assert_eq!((key.calendar, key.tasks), (Level::None, Level::Write));
    let text = keygen(&["--name", "a", "--access", "read", "--tasks", "write"]);
    let key = loaded(&text);
    assert_eq!((key.calendar, key.tasks), (Level::Read, Level::Write));
}

#[test]
fn keygen_mail_only_key() {
    use stalwart_mcp::config::{Level, MailAccess};
    let text = keygen(&["--name", "m", "--mail", "send"]);
    assert!(text.contains("mail = \"send\""), "{text}");
    assert!(
        !text.contains("calendar") && !text.contains("tasks"),
        "{text}"
    );
    let key = loaded(&text);
    assert_eq!(
        (key.calendar, key.tasks, key.mail),
        (Level::None, Level::None, MailAccess::Send)
    );
}

#[test]
fn keygen_refuses_a_key_that_grants_nothing() {
    for args in [
        vec!["--name", "n"],
        vec!["--name", "n", "--mail", "none"],
        vec!["--name", "n", "--calendar", "none", "--tasks", "none"],
        vec![
            "--name",
            "n",
            "--access",
            "write",
            "--calendar",
            "none",
            "--tasks",
            "none",
        ],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
            .arg("keygen")
            .args(&args)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("grants nothing"), "{args:?}: {err}");
        // No key is shown for an entry that would not load.
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains(stalwart_mcp::keys::PREFIX),
            "{args:?}: {text}"
        );
    }
}

#[test]
fn keygen_rejects_an_unknown_level() {
    for flag in ["--calendar", "--tasks", "--access"] {
        let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
            .args(["keygen", "--name", "n", flag, "admin"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{flag}");
    }
}

/// Every commented `[[keys]]` entry of the example is one the server
/// accepts, with the levels its comment promises.
#[test]
fn example_config_keys_load_when_uncommented() {
    use stalwart_mcp::config::{Level, MailAccess};
    let example = std::fs::read_to_string("examples/config.toml").unwrap();
    let mut in_key = false;
    let uncommented: Vec<&str> = example
        .lines()
        .map(|line| {
            in_key = (in_key || line == "# [[keys]]") && !line.is_empty();
            match line.strip_prefix("# ") {
                Some(rest) if in_key => rest,
                _ => line,
            }
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("stalwart-app-password"), "x").unwrap();
    std::fs::write(dir.path().join("config.toml"), uncommented.join("\n")).unwrap();
    let cfg = stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
    let levels: Vec<(&str, Level, Level, MailAccess)> = cfg
        .keys
        .iter()
        .map(|k| (k.name.as_str(), k.calendar, k.tasks, k.mail))
        .collect();
    assert_eq!(
        levels,
        [
            ("claude-ai", Level::Write, Level::Write, MailAccess::None),
            ("task-agent", Level::None, Level::Write, MailAccess::None),
            ("planner", Level::Write, Level::Read, MailAccess::None),
            ("mail-reader", Level::None, Level::None, MailAccess::Read),
        ]
    );
}

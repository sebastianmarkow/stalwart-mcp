use std::process::Command;

#[test]
fn keygen_prints_key_and_matching_snippet() {
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args([
            "keygen",
            "--name",
            "claude-ai",
            "--calendar",
            "write",
            "--tasks",
            "write",
        ])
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
fn keygen_accepts_every_mail_level() {
    for level in ["none", "read", "write", "send"] {
        let text = keygen(&["--name", "m", "--tasks", "read", "--mail", level]);
        assert!(text.contains(&format!("mail = \"{level}\"")), "{text}");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args([
            "keygen", "--name", "m", "--tasks", "read", "--mail", "admin",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "an unknown level is refused");
}

#[test]
fn keygen_snippet_with_mail_is_a_valid_key_entry() {
    let text = keygen(&["--name", "m", "--tasks", "read", "--mail", "read"]);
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

/// What keygen prints for a choice of levels, and what a server reads
/// from it: a side that is `none` is left out.
#[test]
fn keygen_prints_the_levels() {
    use Level::{None as No, Read, Write};
    use stalwart_mcp::config::{Level, MailAccess};
    /// Arguments, lines printed, words not printed, levels loaded.
    type Case = (
        &'static [&'static str],
        &'static [&'static str],
        &'static [&'static str],
        (Level, Level, MailAccess),
    );
    let contacts = loaded(&keygen(&["--name", "k", "--contacts", "write"])).contacts;
    assert_eq!(contacts, Write);
    let cases: [Case; 4] = [
        (
            &["--tasks", "write"],
            &["tasks = \"write\""],
            &["calendar"],
            (No, Write, MailAccess::None),
        ),
        (
            &["--tasks", "write", "--calendar", "none"],
            &["tasks = \"write\""],
            &["calendar"],
            (No, Write, MailAccess::None),
        ),
        (
            &["--calendar", "read", "--tasks", "write"],
            &["calendar = \"read\"", "tasks = \"write\""],
            &[],
            (Read, Write, MailAccess::None),
        ),
        (
            &["--mail", "send"],
            &["mail = \"send\""],
            &["calendar", "tasks", "contacts"],
            (No, No, MailAccess::Send),
        ),
    ];
    for (args, printed, absent, levels) in cases {
        let text = keygen(&[&["--name", "k"], args].concat());
        for line in printed {
            assert!(text.contains(line), "{args:?}: {text}");
        }
        for word in absent {
            assert!(!text.contains(word), "{args:?}: {text}");
        }
        let key = loaded(&text);
        assert_eq!((key.calendar, key.tasks, key.mail), levels, "{args:?}");
    }
}

/// There is no shorthand for both sides: a key names each level.
#[test]
fn keygen_has_no_access_shorthand() {
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["keygen", "--name", "n", "--access", "write"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains(stalwart_mcp::keys::PREFIX),
        "no key is shown"
    );
}

#[test]
fn keygen_refuses_a_key_that_grants_nothing() {
    for args in [
        vec!["--name", "n"],
        vec!["--name", "n", "--mail", "none"],
        vec!["--name", "n", "--calendar", "none", "--tasks", "none"],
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
    for flag in ["--calendar", "--tasks", "--contacts"] {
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
    let contacts: Vec<&str> = cfg
        .keys
        .iter()
        .filter(|k| k.contacts == Level::Write)
        .map(|k| k.name.as_str())
        .collect();
    assert_eq!(contacts, ["contacts-agent"]);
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
            ("contacts-agent", Level::None, Level::None, MailAccess::None),
            ("mail-reader", Level::None, Level::None, MailAccess::Read),
        ]
    );
}

/// The first log line of `serve` with `extra` at the top of its
/// configuration.
fn first_log_line(extra: &str) -> String {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("pw"), "x").unwrap();
    // Readable by others, the file would be the first thing logged.
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.path().join("pw"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let (_, hash) = stalwart_mcp::keys::generate();
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            "{extra}\nlisten = \"127.0.0.1:0\"\ndefault_timezone = \"UTC\"\n\
             [stalwart]\nurl = \"https://mail.example.com\"\nusername = \"a@example.com\"\n\
             password_file = \"pw\"\n[[keys]]\nname = \"k\"\nsha256 = \"{hash}\"\n\
             calendar = \"read\"\n"
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["serve", "--config"])
        .arg(dir.path().join("config.toml"))
        .env_remove("RUST_LOG")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = lines.next().expect("a log line").unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    line
}

#[test]
fn log_format_json_makes_every_line_one_json_object() {
    let line = first_log_line("log_format = \"json\"");
    let object: serde_json::Value = serde_json::from_str(&line).expect(&line);
    assert_eq!(object["level"], "INFO", "{line}");
    assert_eq!(
        object["fields"]["message"], "stalwart-mcp listening",
        "{line}"
    );
    assert!(object["timestamp"].is_string(), "{line}");
    // The fields of the event sit in `fields`, where `jq .fields.keys` finds
    // them, and cannot collide with `level` or `target`.
    assert_eq!(object["fields"]["keys"], 1, "{line}");
}

#[test]
fn log_format_defaults_to_text() {
    for extra in ["", "log_format = \"text\""] {
        let line = first_log_line(extra);
        assert!(serde_json::from_str::<serde_json::Value>(&line).is_err());
        assert!(line.contains("stalwart-mcp listening"), "{line}");
    }
}

/// The release is written down where a reader looks: the newest entry of
/// the changelog is this version and starts with the breaking changes, if it
/// has any, and how to upgrade, and the commands in the documentation name
/// its image.
#[test]
fn the_documentation_is_of_this_version() {
    let version = env!("CARGO_PKG_VERSION");
    let read = |file: &str| {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file))
            .unwrap()
    };
    let changelog = read("CHANGELOG.md");
    let mut entries = changelog.split("\n## [").skip(1);
    let newest = entries.next().expect("an entry");
    assert!(newest.starts_with(&format!("{version}]")), "{version}");
    let sections: Vec<&str> = newest
        .lines()
        .filter_map(|l| l.strip_prefix("### "))
        .collect();
    let breaks = newest.contains("### Breaking changes");
    assert_eq!(sections[0] == "Breaking changes", breaks, "{sections:?}");
    let upgrading = sections[usize::from(breaks)];
    assert!(upgrading.starts_with("Upgrading from "), "{sections:?}");
    // Each breaking change says what to do about it.
    if let Some(rest) = newest.split("### Breaking changes").nth(1) {
        let breaking = rest.split("\n### ").next().unwrap();
        let changes: Vec<&str> = breaking.split("\n- **").skip(1).collect();
        assert!(!changes.is_empty());
        for change in changes {
            assert!(change.contains("Migration:"), "no migration line: {change}");
        }
    }
    assert!(changelog.contains(&format!("\n[{version}]: https://")));
    let minor = version.rsplit_once('.').unwrap().0;
    let readme = read("README.md");
    assert!(
        readme.contains(&format!("stalwart-mcp:{minor}\n"))
            || readme.contains(&format!("stalwart-mcp:{minor} ")),
        "README: image {minor}"
    );
    assert!(
        read("docs/operations.md").contains(&format!("stalwart-mcp:{version} ")),
        "operations: image {version}"
    );
}

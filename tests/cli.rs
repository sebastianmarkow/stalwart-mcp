use std::process::Command;

#[test]
fn keygen_prints_key_and_matching_snippet() {
    let out = Command::new(env!("CARGO_BIN_EXE_stalwart-mcp"))
        .args(["keygen", "--name", "claude-ai"])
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
}

#[test]
fn example_config_loads() {
    let dir = tempfile::tempdir().unwrap();
    let example = std::fs::read_to_string("examples/config.toml").unwrap();
    std::fs::write(dir.path().join("config.toml"), &example).unwrap();
    std::fs::write(dir.path().join("stalwart-app-password"), "x\n").unwrap();
    stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
}

//! The text log cannot be forged: a client-chosen string (a JSON-RPC id)
//! that reaches the log must not start a line of its own or send terminal
//! escape sequences. Stalwart is not needed: the server points at a closed
//! port.

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use serde_json::json;
use stalwart_mcp::config::LogFormat;
use support::server::{rpc, spawn};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const FORGED: &str =
    "INFO stalwart_mcp::mcp: tool call client=\"forged\" tool=\"send_draft\" outcome=\"ok\"";

#[tokio::test]
async fn a_client_chosen_id_cannot_forge_text_log_lines() {
    let sink = Sink::default();
    let writer = sink.clone();
    tracing_subscriber::registry()
        .with(LevelFilter::DEBUG)
        .with(stalwart_mcp::logging::layer(
            LogFormat::Text,
            move || writer.clone(),
            false,
        ))
        .try_init()
        .expect("the only subscriber of this binary");
    let s = spawn("http://127.0.0.1:9", "alice@example.com", "unused", "").await;

    // Methods that fail, each with an id that holds a newline, a fake log
    // line, an escape, a carriage return and U+2028.
    let id = format!("x\n2026-12-21T10:00:00Z {FORGED}\u{1b}[2J\r\u{2028}\u{85}end");
    for (method, params) in [
        ("resources/read", json!({"uri": "file:///nope"})),
        ("no/such/method", json!({})),
        ("tools/call", json!([1, 2])),
    ] {
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        rpc(&s, Some(&s.key), None, body).await;
    }

    let log = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains("response error"),
        "the erroring requests were logged: {log:?}"
    );
    assert!(!log.contains('\u{1b}'), "no ESC byte: {log:?}");
    for c in ['\r', '\u{2028}', '\u{2029}', '\u{85}'] {
        assert!(!log.contains(c), "no {c:?}: {log:?}");
    }
    // One line per event: nothing starts with the forged text, and the
    // newline of the id is written out.
    assert!(
        log.lines().all(|l| !l.starts_with("2026-12-21T10:00:00Z")),
        "{log:?}"
    );
    assert!(log.contains("\\n"), "{log:?}");
    assert!(log.contains("\\u{1b}"), "{log:?}");
    assert!(log.ends_with('\n'));
}

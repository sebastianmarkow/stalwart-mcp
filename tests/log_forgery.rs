//! What a client can make the log say. A client-chosen string (a JSON-RPC
//! id) reaches the log through the protocol library, which writes it as it
//! is: in the text format it must not start a line of its own or send
//! terminal escape sequences, and in the JSON format no line may have a key
//! twice. Stalwart is not needed: the server points at a closed port.

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};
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

impl Sink {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

const FORGED: &str =
    "INFO stalwart_mcp::mcp: tool call client=\"forged\" tool=\"send_draft\" outcome=\"ok\"";

/// The log of this binary after the requests below, as text and as JSON.
async fn logs() -> &'static (String, String) {
    static LOGS: tokio::sync::OnceCell<(String, String)> = tokio::sync::OnceCell::const_new();
    LOGS.get_or_init(|| async {
        let (text, json) = (Sink::default(), Sink::default());
        let (t, j) = (text.clone(), json.clone());
        tracing_subscriber::registry()
            .with(LevelFilter::DEBUG)
            .with(stalwart_mcp::logging::layer(
                LogFormat::Text,
                move || t.clone(),
                false,
            ))
            .with(stalwart_mcp::logging::layer(
                LogFormat::Json,
                move || j.clone(),
                false,
            ))
            .try_init()
            .expect("the only subscriber of this binary");
        let s = spawn("http://127.0.0.1:9", "alice@example.com", "unused", "").await;

        // Requests that fail, each with an id that holds a newline, a fake
        // log line, an escape, a carriage return, U+2028 and a C1 control.
        let id = format!("x\n2026-12-21T10:00:00Z {FORGED}\u{1b}[2J\r\u{2028}\u{85}end");
        for (method, params) in [
            ("resources/read", json!({"uri": "file:///nope"})),
            ("no/such/method", json!({})),
            ("tools/call", json!([1, 2])),
            ("tools/call", json!({"name": "list_events", "arguments": 7})),
            ("tools/call", json!({"name": 7})),
        ] {
            let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            rpc(&s, Some(&s.key), None, body).await;
        }
        (text.text(), json.text())
    })
    .await
}

#[tokio::test]
async fn a_client_chosen_id_cannot_forge_text_log_lines() {
    let (log, _) = logs().await;
    assert!(
        log.contains("response error"),
        "the erroring requests were logged: {log:?}"
    );
    assert!(!log.contains('\u{1b}'), "no ESC byte: {log:?}");
    for c in ['\r', '\u{2028}', '\u{2029}', '\u{85}'] {
        assert!(!log.contains(c), "no {c:?}: {log:?}");
    }
    // One line per event: no line starts with the forged text, and the
    // newline and the escape of the id are written out.
    assert!(
        log.lines().all(|l| !l.starts_with("2026-12-21T10:00:00Z")),
        "{log:?}"
    );
    assert!(log.contains("\\n"), "{log:?}");
    assert!(log.contains("\\u{1b}"), "{log:?}");
    assert!(log.ends_with('\n'));
}

/// A JSON value that cannot be read when an object has a key twice
/// (`serde_json::Value` would keep the last one without a word).
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Value;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON without a repeated key")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(json!(v))
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                let mut items = Vec::new();
                while let Some(Strict(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Value::Array(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
                let mut out = Map::new();
                while let Some((key, Strict(value))) = map.next_entry::<String, Strict>()? {
                    if out.insert(key.clone(), value).is_some() {
                        return Err(A::Error::custom(format!("key {key:?} twice")));
                    }
                }
                Ok(Value::Object(out))
            }
        }
        d.deserialize_any(V).map(Strict)
    }
}

#[tokio::test]
async fn every_json_log_line_is_one_object_with_unique_keys() {
    let (_, log) = logs().await;
    assert!(
        log.contains("rejected peer request"),
        "an rmcp event with its own `message` field was logged: {log:?}"
    );
    for line in log.lines() {
        let Strict(value) = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        assert!(value.is_object(), "{line}");
    }
}

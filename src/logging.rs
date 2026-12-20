//! The log: the text format by default, or one JSON object per line
//! (`log_format` in the configuration).

use tracing::Subscriber;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::config::LogFormat;

/// A layer that writes every event to `writer` in `format`. In JSON, the
/// fields of an event are the object `fields` next to `timestamp`, `level`
/// and `target`, so `jq .fields.tool` finds them. They are not flattened
/// into the line: an event of the protocol library can have a field called
/// `message` of its own, and the line would have the key twice.
pub fn layer<S, W>(format: LogFormat, writer: W, ansi: bool) -> Box<dyn Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let layer = tracing_subscriber::fmt::layer();
    match format {
        LogFormat::Text => layer
            .with_writer(PerEvent {
                inner: writer,
                how: How::Text { colours: ansi },
            })
            .with_ansi(ansi)
            .boxed(),
        LogFormat::Json => layer
            .with_writer(PerEvent {
                inner: writer,
                how: How::Json,
            })
            .json()
            .boxed(),
    }
}

/// How the writer of one event rewrites it before it goes out.
#[derive(Clone, Copy)]
enum How {
    /// Keeps the event on one line (see [`PerEvent`]).
    Text { colours: bool },
    /// Gives a key that an object has twice a name of its own.
    Json,
}

/// A writer that sees a whole event before it writes it, to keep what a
/// client chose from reaching the log as it is. The protocol library logs
/// strings the client chose (a request id) without escaping them, and
/// gives some events a field called `message` next to the message.
///
/// Text: every control character of the event (C0, DEL, C1, U+2028,
/// U+2029) is written as an escape such as `\n` or `\u{1b}`, so a newline
/// cannot start a line the server never wrote and an escape sequence
/// cannot reach the terminal of whoever reads the log; only the newline
/// that ends the event stays. With colours on, the formatter's own colour
/// codes (`ESC [ digits ; m`) stay as well.
///
/// JSON: a key that an object has twice (`message` in `fields`) is kept
/// once under its name and later ones as `message_2`, `message_3`.
#[derive(Clone)]
pub struct PerEvent<W> {
    inner: W,
    how: How,
}

impl<'a, W: MakeWriter<'a>> MakeWriter<'a> for PerEvent<W> {
    type Writer = EventWriter<W::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        EventWriter::new(self.inner.make_writer(), self.how)
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        EventWriter::new(self.inner.make_writer_for(meta), self.how)
    }
}

/// Collects one event and writes it, rewritten, when it is dropped (the
/// formatter writes an event through one writer and drops it).
pub struct EventWriter<W: std::io::Write> {
    inner: W,
    how: How,
    event: Vec<u8>,
}

impl<W: std::io::Write> EventWriter<W> {
    fn new(inner: W, how: How) -> Self {
        Self {
            inner,
            how,
            event: Vec::new(),
        }
    }
}

impl<W: std::io::Write> std::io::Write for EventWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.event.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<W: std::io::Write> Drop for EventWriter<W> {
    fn drop(&mut self) {
        if self.event.is_empty() {
            return;
        }
        let event = String::from_utf8_lossy(&self.event);
        let (body, end) = match event.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (&*event, ""),
        };
        let mut out = match self.how {
            How::Text { colours } => escape(body, colours),
            How::Json => unique_keys(body),
        };
        out.push_str(end);
        let _ = self.inner.write_all(out.as_bytes());
        let _ = self.inner.flush();
    }
}

/// `json` with the later one of a key that an object has twice renamed
/// (`message_2`); `json` as it is when it does not parse.
fn unique_keys(json: &str) -> String {
    use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
    use serde_json::{Map, Value};

    struct Unique(Value);

    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Value;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("JSON")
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
                    Ok(v.into())
                }
                fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                    Ok(v.into())
                }
                fn visit_unit<E>(self) -> Result<Value, E> {
                    Ok(Value::Null)
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                    let mut items = Vec::new();
                    while let Some(Unique(item)) = seq.next_element()? {
                        items.push(item);
                    }
                    Ok(Value::Array(items))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
                    let mut out = Map::new();
                    while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
                        let mut name = key.clone();
                        let mut n = 2;
                        while out.contains_key(&name) {
                            name = format!("{key}_{n}");
                            n += 1;
                        }
                        out.insert(name, value);
                    }
                    Ok(Value::Object(out))
                }
            }
            d.deserialize_any(V).map(Unique)
        }
    }

    serde_json::from_str::<Unique>(json)
        .ok()
        .and_then(|Unique(value)| serde_json::to_string(&value).ok())
        .unwrap_or_else(|| json.to_string())
}

fn is_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

fn escape(text: &str, keep_colours: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if keep_colours
            && c == '\u{1b}'
            && let Some(len) = colour_code(rest)
        {
            out.push_str(&rest[..len]);
            rest = &rest[len..];
            continue;
        }
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if is_control(c) => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The length of the colour code (`ESC [ digits and semicolons m`) at the
/// start of `text`, if there is one.
fn colour_code(text: &str) -> Option<usize> {
    let tail = text.strip_prefix("\u{1b}[")?;
    let digits = tail
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b';')
        .count();
    (tail.as_bytes().get(digits) == Some(&b'm')).then_some(2 + digits + 1)
}

/// Sends the log to standard output, as the environment's `RUST_LOG` says
/// (default: `info`, and `warn` for the protocol library).
pub fn init(format: LogFormat) {
    use std::io::IsTerminal;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,rmcp=warn".into());
    tracing_subscriber::registry()
        .with(filter)
        .with(layer(
            format,
            std::io::stdout,
            std::io::stdout().is_terminal(),
        ))
        .init();
}

#[cfg(test)]
mod tests {
    use super::{escape, unique_keys};

    #[test]
    fn a_repeated_key_is_renamed_and_the_order_kept() {
        let out = unique_keys(
            r#"{"b":1,"fields":{"message":"a","id":"x","message":"b","message":"c"},"a":[{"k":1,"k":2}]}"#,
        );
        assert_eq!(
            out,
            r#"{"b":1,"fields":{"message":"a","id":"x","message_2":"b","message_3":"c"},"a":[{"k":1,"k_2":2}]}"#
        );
        assert_eq!(unique_keys("not json"), "not json");
    }

    #[test]
    fn controls_become_visible_escapes() {
        let out = escape(
            "a\nb\rc\u{1b}[2Jd\u{2028}e\u{2029}f\u{85}g\u{7f}h\ti\0",
            false,
        );
        assert_eq!(
            out,
            "a\\nb\\rc\\u{1b}[2Jd\\u{2028}e\\u{2029}f\\u{85}g\\u{7f}h\\ti\\u{0}"
        );
        assert_eq!(escape("plain ünï text", false), "plain ünï text");
    }

    #[test]
    fn colour_codes_survive_only_when_colours_are_on() {
        let coloured = "\u{1b}[32mINFO\u{1b}[0m x\u{1b}[2J";
        assert_eq!(
            escape(coloured, true),
            "\u{1b}[32mINFO\u{1b}[0m x\\u{1b}[2J"
        );
        assert_eq!(
            escape(coloured, false),
            "\\u{1b}[32mINFO\\u{1b}[0m x\\u{1b}[2J"
        );
    }
}

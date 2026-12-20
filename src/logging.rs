//! The log: the text format by default, or one JSON object per line
//! (`log_format` in the configuration).

use tracing::Subscriber;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::config::LogFormat;

/// A layer that writes every event to `writer` in `format`. The fields of
/// an event are keys of the JSON object itself, next to `timestamp`,
/// `level`, `target` and `message`, so `jq .tool` finds them.
pub fn layer<S, W>(format: LogFormat, writer: W, ansi: bool) -> Box<dyn Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let layer = tracing_subscriber::fmt::layer();
    match format {
        LogFormat::Text => layer
            .with_writer(Escaping {
                inner: writer,
                ansi,
            })
            .with_ansi(ansi)
            .boxed(),
        LogFormat::Json => layer.with_writer(writer).json().flatten_event(true).boxed(),
    }
}

/// A writer for the text format that keeps an event on its own line. The
/// protocol library logs strings the client chose (a request id) as they
/// are, so a newline in one would start a line the server never wrote, and
/// an escape sequence would reach the terminal of whoever reads the log.
/// Every control character of the event (C0, DEL, C1, U+2028, U+2029) is
/// written as an escape such as `\n` or `\u{1b}`; only the newline that ends
/// the event stays. With colours on, the formatter's own colour codes
/// (`ESC [ digits ; m`) stay as well.
#[derive(Clone)]
pub struct Escaping<W> {
    inner: W,
    ansi: bool,
}

impl<'a, W: MakeWriter<'a>> MakeWriter<'a> for Escaping<W> {
    type Writer = EscapingWriter<W::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        EscapingWriter::new(self.inner.make_writer(), self.ansi)
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        EscapingWriter::new(self.inner.make_writer_for(meta), self.ansi)
    }
}

/// Collects one event and writes it, escaped, when it is dropped (the
/// formatter writes an event through one writer and drops it).
pub struct EscapingWriter<W: std::io::Write> {
    inner: W,
    ansi: bool,
    event: Vec<u8>,
}

impl<W: std::io::Write> EscapingWriter<W> {
    fn new(inner: W, ansi: bool) -> Self {
        Self {
            inner,
            ansi,
            event: Vec::new(),
        }
    }
}

impl<W: std::io::Write> std::io::Write for EscapingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.event.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<W: std::io::Write> Drop for EscapingWriter<W> {
    fn drop(&mut self) {
        if self.event.is_empty() {
            return;
        }
        let event = String::from_utf8_lossy(&self.event);
        let (body, end) = match event.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (&*event, ""),
        };
        let mut out = escape(body, self.ansi);
        out.push_str(end);
        let _ = self.inner.write_all(out.as_bytes());
        let _ = self.inner.flush();
    }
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
    use super::escape;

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

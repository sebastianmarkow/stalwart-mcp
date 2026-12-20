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
    let layer = tracing_subscriber::fmt::layer().with_writer(writer);
    match format {
        LogFormat::Text => layer.with_ansi(ansi).boxed(),
        LogFormat::Json => layer.json().flatten_event(true).boxed(),
    }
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

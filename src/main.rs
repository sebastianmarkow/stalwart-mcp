use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the MCP server.
    Serve {
        /// Path to the configuration file.
        #[arg(long)]
        config: PathBuf,
    },
    /// Generate an API key for one client and print its config entry.
    Keygen {
        /// Name of the client, e.g. claude-ai.
        #[arg(long)]
        name: String,
        /// Shorthand for the same level on both sides, calendar and tasks:
        /// read or write. --calendar and --tasks override it for their side.
        #[arg(long, value_enum)]
        access: Option<stalwart_mcp::config::Access>,
        /// What the key may do with events: none, read or write. Default:
        /// the --access level, or none.
        #[arg(long, value_enum)]
        calendar: Option<stalwart_mcp::config::Level>,
        /// What the key may do with tasks: none, read or write. Default:
        /// the --access level, or none.
        #[arg(long, value_enum)]
        tasks: Option<stalwart_mcp::config::Level>,
        /// What the key may do with mail: none, read, write (read, drafts,
        /// organise) or send (drafts only: read, delete, send). Default: none.
        #[arg(long, value_enum)]
        mail: Option<stalwart_mcp::config::MailAccess>,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Keygen {
            name,
            access,
            calendar,
            tasks,
            mail,
        } => {
            use stalwart_mcp::config::{Level, grants_nothing, resolve_levels};
            let (calendar, tasks) = resolve_levels(access, calendar, tasks);
            if grants_nothing(calendar, tasks, mail.unwrap_or_default()) {
                eprintln!(
                    "stalwart-mcp: this key grants nothing: \
                     give it --access, --calendar, --tasks or --mail"
                );
                return ExitCode::FAILURE;
            }
            let (key, hex) = stalwart_mcp::keys::generate();
            println!("Key for {name} (shown once; give it to the client):\n\n  {key}\n");
            println!(
                "Add to the configuration:\n\n[[keys]]\nname = \"{name}\"\nsha256 = \"{hex}\""
            );
            for (side, level) in [("calendar", calendar), ("tasks", tasks)] {
                if level != Level::None {
                    println!("{side} = \"{}\"", level.as_str());
                }
            }
            if let Some(mail) = mail {
                println!("mail = \"{}\"", mail.as_str());
            }
            ExitCode::SUCCESS
        }
        Command::Serve { config } => serve(config),
    }
}

fn serve(path: PathBuf) -> ExitCode {
    use std::io::IsTerminal;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,rmcp=warn".into()),
        )
        .with_ansi(std::io::stdout().is_terminal())
        .init();
    let cfg = match stalwart_mcp::config::Config::load(&path) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("stalwart-mcp: {e}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    runtime.block_on(async move {
        // Before the port opens: a signal that arrives once the server can
        // be seen listening must already find its handler.
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        let mut interrupt = signal(SignalKind::interrupt()).expect("SIGINT handler");
        let listener = match tokio::net::TcpListener::bind(cfg.listen).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("stalwart-mcp: cannot listen on {}: {e}", cfg.listen);
                return ExitCode::FAILURE;
            }
        };
        for w in cfg.warnings() {
            tracing::warn!("{w}");
        }
        tracing::info!(listen = %cfg.listen, keys = cfg.keys.len(), "stalwart-mcp listening");
        let cfg = Arc::new(cfg);
        // Repeat the app password expiry warning once a day.
        let expiry = cfg.clone();
        tokio::spawn(async move {
            let mut every_day = tokio::time::interval(std::time::Duration::from_secs(24 * 3600));
            loop {
                every_day.tick().await;
                if let Some(w) = expiry.expiry_warning(chrono::Utc::now().date_naive()) {
                    tracing::warn!("{w}");
                }
            }
        });
        let timeout = std::time::Duration::from_secs(cfg.limits.header_timeout_secs);
        let app = stalwart_mcp::http::router(cfg);
        let shutdown = async move {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = term.recv() => {}
            }
            tracing::info!("shutting down");
        };
        match stalwart_mcp::http::serve(listener, app, timeout, shutdown).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("stalwart-mcp: {e}");
                ExitCode::FAILURE
            }
        }
    })
}

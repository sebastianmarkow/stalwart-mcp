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
        /// What the key may do with events: none, read or write. Default:
        /// none.
        #[arg(long, value_enum, default_value_t)]
        calendar: stalwart_mcp::config::Level,
        /// What the key may do with tasks: none, read or write. Default:
        /// none.
        #[arg(long, value_enum, default_value_t)]
        tasks: stalwart_mcp::config::Level,
        /// What the key may do with contacts: none, read or write. Default:
        /// none.
        #[arg(long, value_enum, default_value_t)]
        contacts: stalwart_mcp::config::Level,
        /// What the key may do with mail: none, read, write (read, drafts,
        /// organise) or send (all of write, and sending drafts). Default:
        /// none.
        #[arg(long, value_enum)]
        mail: Option<stalwart_mcp::config::MailAccess>,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Keygen {
            name,
            calendar,
            tasks,
            contacts,
            mail,
        } => {
            use stalwart_mcp::config::{Level, grants_nothing};
            if grants_nothing(calendar, tasks, contacts, mail.unwrap_or_default()) {
                eprintln!(
                    "stalwart-mcp: this key grants nothing: \
                     give it --calendar, --tasks, --contacts or --mail"
                );
                return ExitCode::FAILURE;
            }
            let (key, hex) = stalwart_mcp::keys::generate();
            println!("Key for {name} (shown once; give it to the client):\n\n  {key}\n");
            println!(
                "Add to the configuration:\n\n[[keys]]\nname = \"{name}\"\nsha256 = \"{hex}\""
            );
            for (side, level) in [
                ("calendar", calendar),
                ("tasks", tasks),
                ("contacts", contacts),
            ] {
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
    let cfg = match stalwart_mcp::config::Config::load(&path) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("stalwart-mcp: {e}");
            return ExitCode::FAILURE;
        }
    };
    // After the configuration: its `log_format` says how to write.
    stalwart_mcp::logging::init(cfg.log_format);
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
        let app = stalwart_mcp::http::router(Arc::new(cfg));
        let shutdown = async move {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = term.recv() => {}
            }
            tracing::info!("shutting down");
        };
        match stalwart_mcp::http::serve(listener, app, shutdown).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("stalwart-mcp: {e}");
                ExitCode::FAILURE
            }
        }
    })
}

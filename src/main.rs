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
        /// What the key may do: read (read tools only) or write (all tools).
        #[arg(long, value_enum)]
        access: stalwart_mcp::config::Access,
        /// What the key may do with mail: none or read. Default: none.
        #[arg(long, value_enum)]
        mail: Option<stalwart_mcp::config::MailAccess>,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Keygen { name, access, mail } => {
            let (key, hex) = stalwart_mcp::keys::generate();
            println!("Key for {name} (shown once; give it to the client):\n\n  {key}\n");
            println!(
                "Add to the configuration:\n\n[[keys]]\nname = \"{name}\"\nsha256 = \"{hex}\"\naccess = \"{}\"",
                access.as_str()
            );
            if let Some(mail) = mail {
                println!("mail = \"{}\"", mail.as_str());
            }
            ExitCode::SUCCESS
        }
        Command::Serve { config } => serve(config),
    }
}

fn serve(path: PathBuf) -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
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
        let listener = match tokio::net::TcpListener::bind(cfg.listen).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("stalwart-mcp: cannot listen on {}: {e}", cfg.listen);
                return ExitCode::FAILURE;
            }
        };
        tracing::info!(listen = %cfg.listen, keys = cfg.keys.len(), "stalwart-mcp listening");
        let app = stalwart_mcp::http::router(Arc::new(cfg));
        let shutdown = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        match axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("stalwart-mcp: {e}");
                ExitCode::FAILURE
            }
        }
    })
}

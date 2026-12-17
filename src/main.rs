use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate an API key for one client and print its config entry.
    Keygen {
        /// Name of the client, e.g. claude-ai.
        #[arg(long)]
        name: String,
    },
}

fn main() {
    match Cli::parse().command {
        Command::Keygen { name } => {
            let (key, hex) = stalwart_mcp::keys::generate();
            println!("Key for {name} (shown once; give it to the client):\n\n  {key}\n");
            println!(
                "Add to the configuration:\n\n[[keys]]\nname = \"{name}\"\nsha256 = \"{hex}\""
            );
        }
    }
}

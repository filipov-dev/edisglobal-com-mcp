//! Бинарник `edisglobal-com-mcp`: MCP-сервер кабинета EDIS Global и CLI.
//!
//! Логи и диагностика — только в stderr: stdout занят протоколом MCP.

mod cli;
mod profiles;
mod tui;
mod ui;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "edisglobal-com-mcp",
    version,
    about = "MCP server and CLI for the EDIS Global hosting cabinet",
    long_about = "MCP server and CLI for the EDIS Global hosting cabinet. The server manages \
                  the cabinet over MCP: VPS power and ISO operations, OS reinstall, traffic \
                  pool, VNC, reverse DNS, webhooks, account services and the order catalog. \
                  Credentials live only in the system keychain; profiles, credentials and the \
                  access level are managed with `edisglobal-com-mcp ui`."
)]
struct Cli {
    #[command(subcommand)]
    command: cli::Commands,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .init();

    match Cli::parse().command {
        cli::Commands::Serve(args) => cli::serve::run(args).await,
        cli::Commands::Ui(args) => cli::ui::run(args).await,
    }
}

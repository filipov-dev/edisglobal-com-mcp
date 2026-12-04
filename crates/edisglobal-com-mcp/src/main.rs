//! `edisglobal-com-mcp` — MCP-сервер и CLI кабинета EDIS Global.
//!
//! Логи и диагностика — только в stderr: stdout занят протоколом MCP.

mod cli;
mod clients;
mod profiles;
mod ui;

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use mcp_kit::removed::{self, Parsed};

#[derive(Debug, Parser)]
#[command(
    name = "edisglobal-com-mcp",
    version,
    about = "MCP server and CLI for the EDIS Global hosting cabinet",
    long_about = "MCP server and CLI for the EDIS Global hosting cabinet: VPS power, OS \
                  reinstall and ISO images, traffic pool, VNC, reverse DNS, webhooks, account \
                  services and the order catalog, and Looking Glass. Credentials live only in \
                  the system credential store (`auth login` or `connect`); the access level and \
                  the other settings of a profile are changed in `ui`."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the MCP server over stdio with the settings of the profile (read-only by default).
    Serve(cli::serve::ServeArgs),
    /// Call a tool of the server from the console, with the settings of the profile;
    /// without a tool, list the tools.
    Call(cli::call::CallCommand),
    /// Register the server in an MCP client, storing the credentials of its profile first.
    Connect(cli::connect::ConnectArgs),
    /// Manage stored credentials.
    #[command(subcommand)]
    Auth(cli::auth::AuthCommand),
    /// List the toolsets that the settings can choose.
    Toolsets,
    /// Change the settings of the profiles (access, toolsets, limits) in an interactive view;
    /// it also shows registrations in MCP clients, the sign-in to EDIS, and the tools.
    Ui(cli::tui::UiArgs),
    /// Internal: evaluate one `jq` filter for `serve` (JSON on stdin and stdout).
    #[command(name = "jq-worker", hide = true)]
    JqWorker,
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let command = match removed::parse::<Cli>(clients::EXE_STEM) {
        Parsed::Cli(cli) => cli.command,
        Parsed::Removed(removed) => return Ok(removed.report().await),
    };
    match &command {
        // `serve` и `call` включают логи сами, с фильтром из настроек. В `ui` логов нет:
        // терминал занят интерфейсом. `jq-worker` — служебный процесс без логов.
        Command::Serve(_) | Command::Call(_) | Command::Ui(_) | Command::JqWorker => {}
        _ => cli::serve::init_logging(None)?,
    }

    // `call` возвращает 1, если инструмент вернул ошибку; остальные — успех или ошибку.
    match command {
        Command::Serve(args) => cli::serve::run(args).await.map(|()| ExitCode::SUCCESS),
        Command::Call(args) => cli::call::run(args).await,
        Command::Connect(args) => cli::connect::run(args).await.map(|()| ExitCode::SUCCESS),
        Command::Auth(command) => cli::auth::run(command).await.map(|()| ExitCode::SUCCESS),
        Command::Toolsets => cli::toolsets::run().map(|()| ExitCode::SUCCESS),
        Command::Ui(args) => cli::tui::run(args).await.map(|()| ExitCode::SUCCESS),
        Command::JqWorker => cli::jq_worker::run().map(|()| ExitCode::SUCCESS),
    }
}

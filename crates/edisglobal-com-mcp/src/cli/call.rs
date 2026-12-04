//! `edisglobal-com-mcp call` — вызов инструментов сервера из консоли.
//!
//! Сервер собирается так же, как в `serve` ([`Setup`]: настройки профиля, одобрение на
//! macOS), и вызывается MCP-клиентом в этом же процессе ([`mcp_kit::call`]): проверка
//! аргументов, уровни доступа и вырезание учётных данных те же, что у агента. Если в профиле
//! включены наборы по запросу, доступны все наборы.

use std::process::ExitCode;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::call::{self, CallArgs, Session, TerminalIo};

use crate::cli::serve::{Caller, Setup};
use crate::profiles::{DEFAULT_PROFILE, PROFILE_ENV};

const CALL_HELP: &str = "\
Without TOOL, lists the tools the profile can use, with their access level. With TOOL and \
--schema, prints the input schema of the tool. Otherwise calls the tool and prints its result; \
the exit code is 1 when the tool returns an error.

Arguments: `name=value` takes the type from the tool's schema (numbers, booleans, JSON arrays \
and objects), `name:=JSON` is always JSON, and --args takes all arguments as one JSON object \
(`-` reads it from stdin). Examples:
  edisglobal-com-mcp call order_services jq='[.data[] | {kvm_id, status}]'
  edisglobal-com-mcp call kvm_power_state kvm_id=12345
  edisglobal-com-mcp call lg_locations
  edisglobal-com-mcp call api_search query='reverse dns'

Options (--profile, --args, --schema, --yes, --raw) go before the first tool argument: \
everything after it is passed to the tool.

The credentials and the settings are those of the profile, as in `serve`; the settings are \
changed only in `edisglobal-com-mcp ui`. On macOS the access must be approved there. If the \
profile loads toolsets on demand, every toolset is available here. Destructive tools ask for \
confirmation unless --yes is given; they also need `confirm=true`, as for the agent.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CALL_HELP)]
pub struct CallCommand {
    /// Profile with the credentials and the settings of the server.
    #[arg(long, env = PROFILE_ENV, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    #[command(flatten)]
    pub call: CallArgs,
}

pub async fn run(args: CallCommand) -> anyhow::Result<ExitCode> {
    let setup = Setup::start(&args.profile, Caller::Console)?;
    let outcome = call_with(setup, &args.call, &mut TerminalIo::default()).await?;
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Собирает сервер из `setup` и выполняет `call`. Отдельно от [`run`] для тестов.
pub async fn call_with(
    setup: Setup,
    args: &CallArgs,
    io: &mut dyn call::CallIo,
) -> anyhow::Result<call::CallOutcome> {
    let session = Session::start(setup.server()?)
        .await
        .map_err(|err| anyhow!(err))?;
    let outcome = call::run(&session, args, io).await;
    session.close().await;
    outcome.map_err(|err| anyhow!(err))
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::Arc;

    use clap::Parser;
    use edisglobal_com_api::credentials::{CredentialStore, EdisCredentials, InMemoryStore};
    use edisglobal_com_mcp_core::JqRunner;
    use mcp_kit::{AccessLevel, ProfileAccess};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::cli::serve::Endpoints;
    use crate::profiles::Profile;

    const PASSWORD: &str = "test-password-LEAKCHECK-2";

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        call: CallCommand,
    }

    fn parse(args: &[&str]) -> CallCommand {
        let mut argv = vec!["call"];
        argv.extend_from_slice(args);
        Wrapper::try_parse_from(argv).unwrap().call
    }

    #[derive(Default)]
    struct BufferIo {
        out: Vec<u8>,
        confirm: bool,
        asked: Vec<String>,
    }

    impl call::CallIo for BufferIo {
        fn out(&mut self) -> &mut dyn Write {
            &mut self.out
        }
        fn read_stdin(&mut self) -> io::Result<String> {
            Ok(String::new())
        }
        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_owned());
            Ok(self.confirm)
        }
    }

    /// Профиль `ci`, учётные данные в памяти, API — `api`.
    fn setup(args: &CallCommand, settings: &Profile, api: &MockServer) -> Setup {
        let store = InMemoryStore::new();
        store
            .save("ci", &EdisCredentials::new("tester@example.com", PASSWORD))
            .unwrap();
        let endpoints = Endpoints {
            session: api.uri(),
            order: api.uri(),
        };
        let mut setup = Setup::load(
            &args.profile,
            settings,
            Caller::Console,
            Arc::new(store),
            None,
            &endpoints,
        )
        .unwrap();
        // Фильтры — в потоке: бинарник тестов не умеет `jq-worker`.
        setup.options.jq = JqRunner::in_process();
        setup
    }

    fn settings(level: AccessLevel) -> Profile {
        Profile {
            access: ProfileAccess::new(level, Vec::new()),
            toolsets: vec!["order".into()],
            dynamic_toolsets: true,
            ..Profile::default()
        }
    }

    #[test]
    fn parses_the_profile_and_tool_arguments() {
        let args = parse(&["--profile", "ci", "kvm_power_state", "kvm_id=12345"]);
        assert_eq!(args.call.tool.as_deref(), Some("kvm_power_state"));
        assert_eq!(args.call.params, ["kvm_id=12345"]);
        assert_eq!(args.profile, "ci");
        for removed in ["--allow-write", "--toolsets=power"] {
            assert!(
                Wrapper::try_parse_from(["call", removed]).is_err(),
                "{removed}"
            );
        }
    }

    #[tokio::test]
    async fn lists_and_calls_tools_within_the_profile_access() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/account-balance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"balance": "12.50", "currency": "EUR", "pw": PASSWORD}
            })))
            .expect(1)
            .mount(&api)
            .await;

        let args = parse(&["--profile", "ci"]);
        let mut io = BufferIo::default();
        let outcome = call_with(
            setup(&args, &settings(AccessLevel::Read), &api),
            &args.call,
            &mut io,
        )
        .await
        .unwrap();
        assert_eq!(outcome.exit_code(), 0);
        let list = String::from_utf8(io.out).unwrap();
        // В консоли — все наборы, но только чтение и без наборов по запросу.
        assert!(list.contains("order_balance"), "{list}");
        assert!(list.contains("kvm_power_state"), "{list}");
        assert!(!list.contains("kvm_power_on"), "{list}");
        assert!(!list.contains("enable_toolset"), "{list}");

        let args = parse(&["--profile", "ci", "order_balance", "jq=.data"]);
        let mut io = BufferIo::default();
        call_with(
            setup(&args, &settings(AccessLevel::Read), &api),
            &args.call,
            &mut io,
        )
        .await
        .unwrap();
        let out = String::from_utf8(io.out).unwrap();
        assert!(out.contains("12.50"), "{out}");
        assert!(out.contains("[redacted]"), "{out}");
        assert!(!out.contains(PASSWORD), "{out}");
    }

    #[tokio::test]
    async fn destructive_tools_ask_first() {
        let api = MockServer::start().await;
        let args = parse(&[
            "--profile",
            "ci",
            "hooks_delete",
            "kvm_id=1",
            "id=2",
            "confirm=true",
        ]);
        let mut io = BufferIo::default();
        let err = call_with(
            setup(&args, &settings(AccessLevel::Destructive), &api),
            &args.call,
            &mut io,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("hooks_delete"), "{err}");
        assert_eq!(io.asked.len(), 1);
        assert!(api.received_requests().await.unwrap().is_empty());
    }
}

//! `edisglobal-com-mcp ui` — TUI профилей ([`mcp_kit::tui`]): профили и их настройки, права и
//! одобрение на macOS, регистрации в Claude Code и Codex, проверка входа в EDIS и
//! инструменты с вызовом.
//!
//! Настройки сервера меняются только здесь. В этом модуле — сервисная часть
//! ([`EdisAdapter`]): чтение и запись `profiles.toml`, проверка настроек как при запуске
//! ([`check_config`]), состояние учётных данных (без самих значений), проверка входа в
//! кабинет, сборка сервера и повторная регистрация. Сервер собирается так же, как `serve`
//! ([`Setup`]): действуют только одобренные права; наборы —
//! [`ProfileConfig::console_toolsets`].
//!
//! Создавать и удалять профили и вводить учётные данные TUI `mcp-kit` не умеет: для этого
//! `auth login`, `connect` и `auth logout --forget`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::anyhow;
use clap::Args;
use edisglobal_com_api::EdisError;
use edisglobal_com_api::credentials::{CredentialStore, KeyringStore};
use edisglobal_com_mcp_core::available_toolsets;
use mcp_kit::approval;
use mcp_kit::call::Session;
use mcp_kit::registrations::{self, Registration, ServerIdentity};
use mcp_kit::removed;
use mcp_kit::settings::{ProfileConfig, SettingsSpec, ToolsetChoice};
use mcp_kit::tui::{self, Field, ProfileView, ServiceAdapter};
use rmcp::model::{CallToolResult, JsonObject, Tool};

use crate::cli::serve::{Caller, Endpoints, Setup, check_config};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{EXE_STEM, IDENTITY, Scope, ServerSpec, codex};
use crate::profiles::{Profile, ProfileRepo};
use crate::ui::CaptureUi;

const UI_HELP: &str = "\
Tabs of the selected profile:
  1 Profile   whether credentials are stored (never their values), the access and whether it
              is approved
  2 Settings  access, directories for local files, toolsets, request timeout, response limit
              and logs of the server
  3 Clients   where the server is registered in Claude Code and Codex, and what is wrong there
  4 Account   whether the stored credentials sign in to EDIS Global and how many VPS they see
  5 Tools     the tools the profile gives the agent; with toolsets on demand, the tools of
              every toolset

Settings: the right arrow moves to the rows, Enter or Space changes a row, x removes or resets \
it, r, w and d set the access level, a adds a directory, * turns on all toolsets and 0 the \
default ones, u undoes the changes, s saves them. The settings take effect after the MCP client \
restarts. On macOS, saving more access than was approved (the level or the directories) asks \
for Touch ID or the macOS password; access that is not approved does not take effect.

Clients: f registers the selected entry again as `edisglobal-com-mcp serve --profile <profile>`.

Profiles and credentials are not created here: use `edisglobal-com-mcp auth login --profile \
<name>` or `edisglobal-com-mcp connect <client>`; `edisglobal-com-mcp auth logout --forget` \
removes a profile.";

#[derive(Debug, Clone, Args)]
#[command(after_help = UI_HELP)]
pub struct UiArgs {}

pub async fn run(_args: UiArgs) -> anyhow::Result<()> {
    let adapter = EdisAdapter {
        repo: ProfileRepo::open_default()?,
        store: Arc::new(KeyringStore),
        endpoints: Endpoints::default(),
        exe: mcp_kit::exe::registration_path()
            .map_err(|err| anyhow!("cannot determine the path of {EXE_STEM}: {err}"))?,
        codex_home: codex::default_codex_home().ok(),
    };
    tui::run(&adapter).await.map_err(|err| anyhow!(err))
}

/// Сервисная часть TUI для EDIS Global.
pub struct EdisAdapter {
    pub repo: ProfileRepo,
    pub store: Arc<dyn CredentialStore>,
    pub endpoints: Endpoints,
    /// Путь к бинарнику для повторной регистрации.
    pub exe: PathBuf,
    /// `$CODEX_HOME`; `None` — не определить (тогда Codex не регистрируется заново).
    pub codex_home: Option<PathBuf>,
}

impl EdisAdapter {
    fn settings_of(&self, profile: &str) -> Result<Profile, String> {
        self.repo
            .settings(profile)
            .map_err(|err| format!("{err:#}"))
    }

    /// Сервер профиля, как у `serve`, с наборами для консоли.
    fn setup(&self, profile: &str) -> Result<Setup, String> {
        let settings = self.settings_of(profile)?;
        let approvals = approval::platform_store(EXE_STEM);
        Setup::load(
            profile,
            &settings,
            Caller::Console,
            Arc::clone(&self.store),
            approvals.as_deref(),
            &self.endpoints,
        )
        .map_err(|err| format!("{err:#}"))
    }

    async fn session(&self, profile: &str) -> Result<Session, String> {
        let server = self
            .setup(profile)?
            .server()
            .map_err(|err| format!("{err:#}"))?;
        Session::start(server).await.map_err(|err| err.to_string())
    }

    fn profile_fields(&self, name: &str, settings: &Profile) -> Vec<Field> {
        let credentials = match self.store.load(name) {
            Ok(Some(_)) => "stored in the system credential store".to_owned(),
            Ok(None) => format!("missing: run `{EXE_STEM} auth login --profile {name}`"),
            Err(err) => format!("cannot read the credential store: {err}"),
        };
        vec![
            Field::new("Credentials", credentials),
            Field::new(
                "Connected to",
                settings.client.clone().unwrap_or_else(|| "-".into()),
            ),
        ]
    }
}

impl ServiceAdapter for EdisAdapter {
    fn bin(&self) -> &str {
        EXE_STEM
    }

    fn service_name(&self) -> &str {
        "EDIS Global"
    }

    fn identity(&self) -> ServerIdentity<'_> {
        IDENTITY
    }

    fn load_profiles(&self) -> Result<Vec<ProfileView>, String> {
        let profiles = self.repo.list().map_err(|err| format!("{err:#}"))?;
        Ok(profiles
            .iter()
            .map(|(name, settings)| ProfileView {
                name: name.clone(),
                config: settings.config(),
                fields: self.profile_fields(name, settings),
            })
            .collect())
    }

    fn settings(&self) -> SettingsSpec {
        SettingsSpec {
            toolsets: available_toolsets()
                .into_iter()
                .map(|toolset| ToolsetChoice {
                    slug: toolset.slug.to_owned(),
                    description: format!("{} ({} tools)", toolset.description, toolset.operations),
                    // Без выбора включены все наборы.
                    default: toolset.default,
                })
                .collect(),
            dynamic_toolsets: true,
            // Дополнительных прав у сервера нет: только уровень и каталоги файлов.
            grants: Vec::new(),
        }
    }

    fn check_config(&self, config: &ProfileConfig) -> Result<(), String> {
        check_config(config)
            .map(|_| ())
            .map_err(|err| format!("{err:#}"))
    }

    fn save_config(&self, profile: &str, config: &ProfileConfig) -> Result<(), String> {
        let mut settings = self.settings_of(profile)?;
        settings.set_config(config);
        self.repo
            .upsert(profile, settings)
            .map_err(|err| format!("{err:#}"))
    }

    async fn check_account(&self, profile: &str) -> Result<Vec<Field>, String> {
        let setup = self.setup(profile)?;
        Ok(account_fields(
            setup.client.refresh_sessions().await,
            profile,
        ))
    }

    async fn tools(&self, profile: &str) -> Result<Vec<Tool>, String> {
        let session = self.session(profile).await?;
        let tools = session.tools().await.map_err(|err| err.to_string());
        session.close().await;
        tools
    }

    async fn call_tool(
        &self,
        profile: &str,
        tool: &str,
        arguments: JsonObject,
    ) -> Result<CallToolResult, String> {
        let session = self.session(profile).await?;
        let result = session
            .call(tool, arguments)
            .await
            .map_err(|err| err.to_string());
        session.close().await;
        result
    }

    fn reregister(&self, registration: &Registration) -> Result<String, String> {
        reregister(
            registration,
            &self.exe,
            self.codex_home.as_deref(),
            std::env::current_dir().ok().as_deref(),
            &mut SystemRunner,
        )
    }
}

/// Что видно учётным данным: вход в кабинет и число VPS. Идентификаторы VPS и хосты не
/// показываются.
fn account_fields<T>(sessions: Result<Vec<T>, EdisError>, profile: &str) -> Vec<Field> {
    match sessions {
        Ok(sessions) => vec![
            Field::new("Sign-in", "valid"),
            Field::new("VPS", format!("{} active (Management API)", sessions.len())),
        ],
        Err(EdisError::NoVps) => vec![
            Field::new("Sign-in", "valid"),
            Field::new(
                "VPS",
                "none active: only the Order API and Looking Glass work",
            ),
        ],
        Err(EdisError::NoCredentials { .. }) => vec![Field::new(
            "Sign-in",
            format!("no credentials: run `{EXE_STEM} auth login --profile {profile}`"),
        )],
        Err(EdisError::AuthRejected) => vec![Field::new(
            "Sign-in",
            format!(
                "rejected: check that API access is enabled in the client portal, or store new \
                 credentials with `{EXE_STEM} auth login --profile {profile}`"
            ),
        )],
        Err(err) => vec![Field::new("Sign-in", format!("failed: {err}"))],
    }
}

/// Регистрирует запись заново: `serve --profile <профиль>` и путь к текущему бинарнику; имя,
/// область и окружение остаются. Если так записать нельзя, ошибка говорит, что сделать
/// руками. Удалённые флаги записи перечисляются: в профиле этих настроек могло не быть.
fn reregister(
    registration: &Registration,
    exe: &Path,
    codex_home: Option<&Path>,
    cwd: Option<&Path>,
    runner: &mut dyn CommandRunner,
) -> Result<String, String> {
    let name = &registration.name;
    if !registration.is_stdio_serve() {
        return Err(format!(
            "`{name}` does not run `{EXE_STEM} serve` over stdio; change it by hand"
        ));
    }
    let spec = ServerSpec::new(name, exe, &registration.serve.profile)
        .map_err(|err| format!("{err:#}"))?;
    let removed = if registration.serve.removed.is_empty() {
        String::new()
    } else {
        format!(
            ". Removed options: {}. Check them on tab 2 (Settings): the profile may not have \
             these settings",
            removed::describe(&registration.serve.removed)
        )
    };
    let by_hand = |reason: &str| {
        format!(
            "`{name}` {reason}; change its command there by hand to `{}`{removed}",
            spec.display()
        )
    };

    let mut ui = CaptureUi::default();
    let done = match registration.client {
        registrations::Client::ClaudeCode => {
            let scope = match &registration.scope {
                registrations::Scope::User => Scope::User,
                registrations::Scope::Project(dir) if Some(dir.as_path()) == cwd => Scope::Project,
                other => return Err(by_hand(&format!("is registered for {other}"))),
            };
            // `claude mcp` заменяет запись целиком, а значения переменных программа не читает
            // и в аргументы не передаёт.
            if !registration.env_names.is_empty() {
                return Err(by_hand(&format!(
                    "has environment variables ({}) that a new registration would lose",
                    registration.env_names.join(", ")
                )));
            }
            claude::register(runner, &mut ui, scope, &spec, true)
        }
        registrations::Client::Codex => {
            let home = codex_home.ok_or("cannot determine $CODEX_HOME")?;
            codex::register(&mut ui, home, &spec, true)
        }
    }
    .map_err(|err| format!("{err:#}"))?;
    if !done {
        return Err(ui
            .lines
            .last()
            .cloned()
            .unwrap_or_else(|| "not changed".into()));
    }
    Ok(format!(
        "{} now runs `{}` as `{name}`; restart the client to pick it up{removed}",
        registration.client.display_name(),
        spec.display(),
    ))
}

#[cfg(test)]
mod tests {
    use edisglobal_com_api::credentials::{EdisCredentials, InMemoryStore};
    use mcp_kit::settings::Limits;
    use mcp_kit::{AccessLevel, ProfileAccess};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::clients::claude::testing::FakeRunner;
    use crate::clients::{SERVER_NAME, TEST_EXE};
    use crate::profiles::DEFAULT_PROFILE;

    const PASSWORD: &str = "test-password-LEAKCHECK-3";

    fn adapter(dir: &Path, store: InMemoryStore, api: Option<&MockServer>) -> EdisAdapter {
        let endpoints = api.map_or_else(Endpoints::default, |api| Endpoints {
            session: api.uri(),
            order: api.uri(),
        });
        EdisAdapter {
            repo: ProfileRepo::in_dir(dir.join("config")),
            store: Arc::new(store),
            endpoints,
            exe: PathBuf::from(TEST_EXE),
            codex_home: Some(dir.join("codex")),
        }
    }

    fn with_credentials(profile: &str) -> InMemoryStore {
        let store = InMemoryStore::new();
        store
            .save(
                profile,
                &EdisCredentials::new("tester@example.com", PASSWORD),
            )
            .unwrap();
        store
    }

    #[test]
    fn shows_profiles_without_credentials_and_saves_settings() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = adapter(dir.path(), with_credentials("work"), None);
        adapter
            .repo
            .upsert(
                "work",
                Profile {
                    client: Some("codex".into()),
                    access: ProfileAccess::new(AccessLevel::Write, Vec::new()),
                    toolsets: vec!["power".into()],
                    ..Profile::default()
                },
            )
            .unwrap();
        adapter.repo.upsert("empty", Profile::default()).unwrap();

        let profiles = adapter.load_profiles().unwrap();
        assert_eq!(profiles.len(), 2);
        let work = profiles.iter().find(|p| p.name == "work").unwrap();
        assert_eq!(work.config.access.level, AccessLevel::Write);
        assert_eq!(work.config.toolsets, ["power"]);
        let text = format!("{:?}", work.fields);
        assert!(
            text.contains("stored in the system credential store"),
            "{text}"
        );
        assert!(text.contains("codex"), "{text}");
        assert!(
            !text.contains(PASSWORD) && !text.contains("tester@"),
            "{text}"
        );
        let empty = profiles.iter().find(|p| p.name == "empty").unwrap();
        assert!(format!("{:?}", empty.fields).contains("auth login --profile empty"));

        let config = ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Destructive, vec![dir.path().join("files")]),
            toolsets: vec!["install".into()],
            dynamic_toolsets: true,
            tools_file: Vec::new(),
            limits: Limits {
                timeout: Some(5),
                max_response_bytes: Some(1000),
                log_level: Some("debug".into()),
            },
        };
        adapter.save_config("work", &config).unwrap();
        let saved = adapter.repo.get("work").unwrap().unwrap();
        assert_eq!(saved.config(), config);
        assert_eq!(saved.client.as_deref(), Some("codex"));
    }

    #[test]
    fn settings_are_checked_like_at_startup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let adapter = adapter(&root, InMemoryStore::new(), None);
        let config = ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Write, vec![root.clone()]),
            toolsets: vec!["all".into()],
            ..ProfileConfig::default()
        };
        adapter.check_config(&config).unwrap();
        for (bad, expected) in [
            (
                ProfileConfig {
                    access: ProfileAccess::new(AccessLevel::Read, vec![root.join("missing")]),
                    ..config.clone()
                },
                "missing",
            ),
            (
                ProfileConfig {
                    toolsets: vec!["nope".into()],
                    ..config.clone()
                },
                "nope",
            ),
            (
                ProfileConfig {
                    tools_file: vec![root.join("tools.toml")],
                    ..config.clone()
                },
                "custom tools files are not supported",
            ),
            (
                ProfileConfig {
                    limits: Limits {
                        log_level: Some("edis=loud".into()),
                        ..Limits::default()
                    },
                    ..config.clone()
                },
                "`log_level`",
            ),
        ] {
            let err = adapter.check_config(&bad).unwrap_err();
            assert!(err.contains(expected), "{expected}: {err}");
        }
    }

    #[test]
    fn settings_offer_every_toolset_and_no_grants() {
        let dir = tempfile::tempdir().unwrap();
        let spec = adapter(dir.path(), InMemoryStore::new(), None).settings();
        assert_eq!(spec.toolsets.len(), available_toolsets().len());
        assert!(spec.toolsets.iter().all(|toolset| toolset.default));
        assert!(spec.dynamic_toolsets);
        assert!(spec.grants.is_empty());
    }

    #[tokio::test]
    async fn account_shows_the_sign_in_and_vps_count() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(edisglobal_com_api::spec::AUTH_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {}})))
            .mount(&api)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let adapter = adapter(dir.path(), with_credentials("work"), Some(&api));
        adapter.repo.ensure("work", None).unwrap();
        let fields = adapter.check_account("work").await.unwrap();
        let text = format!("{fields:?}");
        assert!(text.contains("valid"), "{text}");
        assert!(text.contains("none active"), "{text}");

        let fields = adapter.check_account("other").await.unwrap();
        let text = format!("{fields:?}");
        assert!(text.contains("auth login --profile other"), "{text}");
    }

    #[test]
    fn rejected_sign_in_is_explained() {
        let fields = account_fields::<()>(Err(EdisError::AuthRejected), "work");
        assert!(fields[0].value.contains("API access"), "{fields:?}");
        let fields = account_fields(Ok(vec![(), ()]), "work");
        assert!(fields[1].value.starts_with("2 active"), "{fields:?}");
    }

    #[tokio::test]
    async fn tools_follow_the_profile_access() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = adapter(dir.path(), InMemoryStore::new(), None);
        adapter.repo.ensure("work", None).unwrap();
        let tools = adapter.tools("work").await.unwrap();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert!(names.contains(&"kvm_power_state"), "{names:?}");
        assert!(names.contains(&"api_request"), "{names:?}");
        assert!(!names.contains(&"kvm_power_on"), "{names:?}");
    }

    fn registration(
        client: registrations::Client,
        scope: registrations::Scope,
        args: &[&str],
    ) -> Registration {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        Registration {
            client,
            scope,
            name: SERVER_NAME.into(),
            command: PathBuf::from(TEST_EXE),
            serve: registrations::parse_serve(&args, None, DEFAULT_PROFILE),
            args,
            env_names: vec![],
            enabled: true,
        }
    }

    #[test]
    fn reregisters_codex_with_the_profile_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex");
        std::fs::create_dir_all(&home).unwrap();
        let args = ["serve", "--profile", "work", "--allow-write"];
        std::fs::write(
            codex::config_path(&home),
            format!(
                "[mcp_servers.edisglobal-com]\ncommand = {TEST_EXE:?}\nargs = {args:?}\n\
                 tool_timeout_sec = 30\n"
            ),
        )
        .unwrap();
        let reg = registration(
            registrations::Client::Codex,
            registrations::Scope::User,
            &args,
        );
        let mut runner = FakeRunner::default();
        let message =
            reregister(&reg, Path::new(TEST_EXE), Some(&home), None, &mut runner).unwrap();
        assert!(message.contains("Codex now runs"), "{message}");
        assert!(
            message.contains("Removed options: `--allow-write`"),
            "{message}"
        );
        let text = std::fs::read_to_string(codex::config_path(&home)).unwrap();
        assert!(
            text.contains(r#"args = ["serve", "--profile", "work"]"#),
            "{text}"
        );
        assert!(text.contains("tool_timeout_sec = 30"), "{text}");
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn reregisters_claude_code_with_the_profile_only() {
        let reg = registration(
            registrations::Client::ClaudeCode,
            registrations::Scope::User,
            &["serve"],
        );
        let mut runner = FakeRunner::default();
        let message = reregister(&reg, Path::new(TEST_EXE), None, None, &mut runner).unwrap();
        assert!(message.contains("Claude Code now runs"), "{message}");
        assert_eq!(
            runner.calls,
            [[
                "mcp",
                "add",
                "--scope",
                "user",
                SERVER_NAME,
                "--",
                TEST_EXE,
                "serve",
                "--profile",
                "default"
            ]]
        );

        let mut with_env = reg.clone();
        with_env.env_names = vec!["RUST_LOG".into()];
        let err = reregister(&with_env, Path::new(TEST_EXE), None, None, &mut runner).unwrap_err();
        assert!(err.contains("RUST_LOG") && err.contains("by hand"), "{err}");
    }

    #[test]
    fn identity_matches_own_registrations() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = adapter(dir.path(), InMemoryStore::new(), None);
        let found = registrations::codex_toml(
            &format!(
                "[mcp_servers.edisglobal-com]\ncommand = {TEST_EXE:?}\nargs = [\"serve\", \
                 \"--profile\", \"default\"]\n\n\
                 [mcp_servers.other]\ncommand = \"/usr/bin/node\"\nargs = []\n"
            ),
            &adapter.identity(),
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].serve.profile, DEFAULT_PROFILE);
        assert!(found[0].serve.removed.is_empty());
    }
}

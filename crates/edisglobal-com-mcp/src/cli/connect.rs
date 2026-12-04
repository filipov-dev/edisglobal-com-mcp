//! `edisglobal-com-mcp connect` — подключение сервера к MCP-клиенту.
//!
//! Сценарий: email (видимый ввод) и пароль (скрытый ввод) кабинета, если для профиля их ещё
//! нет → проверка входом в EDIS → учётные данные в системное хранилище, профиль в
//! `profiles.toml` → регистрация `serve --profile <имя>` в клиенте после подтверждения. Новый
//! профиль — только чтение; настройки существующего не меняются (их меняет
//! `edisglobal-com-mcp ui`). Учётные данные не попадают ни в аргументы, ни в конфигурацию
//! клиента.

use std::path::PathBuf;

use anyhow::Context;
use clap::Args;
use edisglobal_com_api::credentials::{CredentialStore, KeyringStore};
use mcp_kit::registrations::ConfigPaths;

use crate::cli::auth::{CredentialVerifier, EdisVerifier, check_and_store, prompt_credentials};
use crate::clients::claude::{self, CommandRunner, SystemRunner};
use crate::clients::{ClientKind, EXE_STEM, SERVER_NAME, Scope, ServerSpec, codex};
use crate::profiles::{ProfileRepo, validate_profile_name};
use crate::ui::{TerminalUi, Ui};

#[derive(Debug, Args)]
#[command(after_help = "\
The email is read with visible input and the password with hidden input; both are stored only \
in the system credential store (macOS Keychain, Windows Credential Manager or Secret Service on \
Linux) under the profile name. If the profile already has credentials, they are reused. The \
client config gets only the command `edisglobal-com-mcp serve --profile <profile>`.

A new profile is read-only; an existing profile keeps its settings. Change the access and the \
other settings in `edisglobal-com-mcp ui`.

If the client already has an `edisglobal-com` entry that runs edisglobal-com-mcp, Codex gets \
the new command and keeps the rest of the entry. Claude Code can only replace the whole entry, \
so connect first reads the entry: if it already has this command, it stays as it is; if it sets \
environment variables, connect changes nothing (even with --yes) and says what to do.

Profiles created by version 0.1 (with `ui`) keep working: to register one of them, pass its \
name, for example `--profile default`.")]
pub struct ConnectArgs {
    /// MCP client to register the server in.
    #[arg(value_enum)]
    pub client: ClientKind,
    /// Profile name. Defaults to the client name.
    #[arg(long)]
    pub profile: Option<String>,
    /// Where to register the server in the client. Codex supports only `user`.
    #[arg(long, value_enum, default_value_t = Scope::User)]
    pub scope: Scope,
    /// Do not ask for confirmation before changing the client config.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Store new credentials without signing in to EDIS.
    #[arg(long)]
    pub skip_check: bool,
}

impl ConnectArgs {
    /// Имя профиля: явное или по имени клиента.
    fn profile(&self) -> &str {
        self.profile
            .as_deref()
            .unwrap_or_else(|| self.client.name())
    }
}

pub async fn run(args: ConnectArgs) -> anyhow::Result<()> {
    let exe = mcp_kit::exe::registration_path()
        .with_context(|| format!("cannot determine the path of {EXE_STEM}"))?;
    let codex_home = match args.client {
        ClientKind::Codex => codex::default_codex_home()?,
        ClientKind::ClaudeCode => PathBuf::new(),
    };
    let repo = ProfileRepo::open_default()?;
    let verifier = EdisVerifier::default();
    let mut env = ConnectEnv {
        store: &KeyringStore,
        repo: &repo,
        verifier: (!args.skip_check).then_some(&verifier),
        runner: &mut SystemRunner,
        ui: &mut TerminalUi,
        exe,
        paths: ConfigPaths::discover(std::env::current_dir().ok().as_deref()),
        codex_home,
    };
    connect(&mut env, &args).await
}

/// Зависимости `connect`; в тестах подменяются хранилищем в памяти и временными каталогами.
pub struct ConnectEnv<'a, V> {
    pub store: &'a dyn CredentialStore,
    pub repo: &'a ProfileRepo,
    /// Проверка новых учётных данных; `None` — без проверки (`--skip-check`).
    pub verifier: Option<&'a V>,
    pub runner: &'a mut dyn CommandRunner,
    pub ui: &'a mut dyn Ui,
    pub exe: PathBuf,
    /// Файлы, в которых ищется готовая запись Claude Code.
    pub paths: ConfigPaths,
    pub codex_home: PathBuf,
}

pub async fn connect<V: CredentialVerifier>(
    env: &mut ConnectEnv<'_, V>,
    args: &ConnectArgs,
) -> anyhow::Result<()> {
    let client = args.client;
    let profile = args.profile();
    validate_profile_name(profile)?;
    let spec = ServerSpec::new(SERVER_NAME, &env.exe, profile)?;

    // Проверки клиента — до ввода учётных данных, чтобы не просить их зря.
    let up_to_date = match client {
        ClientKind::ClaudeCode => claude::is_up_to_date(&env.paths, args.scope, &spec)?,
        ClientKind::Codex => {
            codex::ensure_scope(args.scope)?;
            false
        }
    };
    if client == ClientKind::ClaudeCode && !up_to_date {
        claude::ensure_available(env.runner)?;
    }
    let mut settings = env.repo.settings(profile)?;

    if env.store.load(profile)?.is_some() {
        env.ui.say(&format!(
            "Using the credentials already stored for profile `{profile}`. \
             To replace them run `{EXE_STEM} auth login --profile {profile}`."
        ));
    } else {
        let credentials = prompt_credentials(env.ui, profile)?;
        check_and_store(env.store, env.verifier, env.ui, profile, &credentials).await?;
    }

    settings.client = Some(client.name().to_owned());
    env.repo.upsert(profile, settings)?;
    env.ui.say(&format!(
        "Profile `{profile}` saved to {}.",
        env.repo.path().display()
    ));

    let registered = match client {
        ClientKind::ClaudeCode if up_to_date => {
            env.ui.say("Claude Code config already up to date.");
            true
        }
        ClientKind::ClaudeCode => {
            claude::register(env.runner, env.ui, args.scope, &spec, args.yes)?
        }
        ClientKind::Codex => codex::register(env.ui, &env.codex_home, &spec, args.yes)?,
    };
    if registered {
        env.ui.say(&format!(
            "Done: {} now runs `{}`. Restart the client to pick it up.",
            client.display_name(),
            spec.display()
        ));
    } else {
        env.ui.say(&format!(
            "{} config was not changed. The credentials and the profile are kept; re-run \
             `{EXE_STEM} connect {}` to register later.",
            client.display_name(),
            client.name()
        ));
    }
    env.ui.say(&format!(
        "Change the access and the other settings of the profile in `{EXE_STEM} ui`."
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use edisglobal_com_api::credentials::{EdisCredentials, InMemoryStore};
    use mcp_kit::{AccessLevel, ProfileAccess};

    use super::*;
    use crate::cli::auth::testing::FakeVerifier;
    use crate::clients::TEST_EXE;
    use crate::clients::claude::testing::FakeRunner;
    use crate::profiles::Profile;
    use crate::ui::testing::ScriptedUi;

    const PASSWORD: &str = "good-password-LEAKCHECK";

    struct Fixture {
        _dir: tempfile::TempDir,
        store: InMemoryStore,
        repo: ProfileRepo,
        verifier: FakeVerifier,
        runner: FakeRunner,
        ui: ScriptedUi,
        paths: ConfigPaths,
        codex_home: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            Self {
                store: InMemoryStore::new(),
                repo: ProfileRepo::in_dir(dir.path().join("config")),
                verifier: FakeVerifier {
                    valid_password: PASSWORD.into(),
                },
                runner: FakeRunner::default(),
                ui: ScriptedUi::default(),
                paths: ConfigPaths {
                    claude_json: Some(dir.path().join(".claude.json")),
                    project_mcp_json: Some(dir.path().join(".mcp.json")),
                    codex_config: None,
                },
                codex_home: dir.path().join("codex"),
                _dir: dir,
            }
        }

        fn credentials(&mut self, email: &str, password: &str) {
            self.ui.inputs = [email.to_owned()].into();
            self.ui.passwords = [password.to_owned()].into();
        }

        fn stored(&self, profile: &str) {
            self.store
                .save(
                    profile,
                    &EdisCredentials::new("tester@example.com", PASSWORD),
                )
                .unwrap();
        }

        async fn connect(&mut self, args: &ConnectArgs) -> anyhow::Result<()> {
            let mut env = ConnectEnv {
                store: &self.store,
                repo: &self.repo,
                verifier: (!args.skip_check).then_some(&self.verifier),
                runner: &mut self.runner,
                ui: &mut self.ui,
                exe: PathBuf::from(TEST_EXE),
                paths: self.paths.clone(),
                codex_home: self.codex_home.clone(),
            };
            connect(&mut env, args).await
        }

        fn claude_entry(&self, command: &str, env: serde_json::Value) {
            let config = serde_json::json!({"mcpServers": {"edisglobal-com": {
                "command": command, "args": ["serve", "--profile", "claude-code"], "env": env
            }}});
            fs::write(self.paths.claude_json.as_ref().unwrap(), config.to_string()).unwrap();
        }
    }

    fn args(client: ClientKind) -> ConnectArgs {
        ConnectArgs {
            client,
            profile: None,
            scope: Scope::User,
            yes: false,
            skip_check: false,
        }
    }

    #[tokio::test]
    async fn codex_flow_stores_credentials_profile_and_config() {
        let mut fx = Fixture::new();
        fx.credentials("tester@example.com", PASSWORD);
        fx.ui.answers = [true].into();
        fx.connect(&args(ClientKind::Codex)).await.unwrap();

        assert_eq!(
            fx.store.load("codex").unwrap().unwrap().email(),
            "tester@example.com"
        );
        assert_eq!(
            fx.repo.get("codex").unwrap(),
            Some(Profile {
                client: Some("codex".into()),
                ..Profile::default()
            })
        );
        let config = fs::read_to_string(codex::config_path(&fx.codex_home)).unwrap();
        assert!(
            config.contains(r#"args = ["serve", "--profile", "codex"]"#),
            "{config}"
        );
        let output = fx.ui.text();
        assert!(output.contains("2 active VPS"), "{output}");
        assert!(output.contains("edisglobal-com-mcp ui"), "{output}");
        for secret in [PASSWORD, "tester@example.com"] {
            assert!(!output.contains(secret), "{output}");
            assert!(!config.contains(secret), "{config}");
        }
        assert!(fx.runner.calls.is_empty());
    }

    #[tokio::test]
    async fn an_existing_profile_keeps_its_settings_and_credentials() {
        let mut fx = Fixture::new();
        fx.stored("default");
        let settings = Profile {
            access: ProfileAccess::new(AccessLevel::Destructive, Vec::new()),
            toolsets: vec!["power".into()],
            dynamic_toolsets: true,
            timeout: Some(5),
            ..Profile::default()
        };
        fx.repo.upsert("default", settings.clone()).unwrap();
        let mut args = args(ClientKind::Codex);
        args.yes = true;
        args.profile = Some("default".into());
        fx.connect(&args).await.unwrap();
        assert!(fx.ui.prompts.is_empty(), "{:?}", fx.ui.prompts);
        assert_eq!(
            fx.repo.get("default").unwrap(),
            Some(Profile {
                client: Some("codex".into()),
                ..settings
            })
        );
        let config = fs::read_to_string(codex::config_path(&fx.codex_home)).unwrap();
        assert!(
            config.contains(r#"args = ["serve", "--profile", "default"]"#),
            "{config}"
        );
    }

    #[tokio::test]
    async fn rejected_credentials_change_nothing() {
        let mut fx = Fixture::new();
        fx.credentials("tester@example.com", "wrong");
        let err = fx.connect(&args(ClientKind::Codex)).await.unwrap_err();
        assert!(err.to_string().contains("rejected"), "{err}");
        assert!(fx.store.load("codex").unwrap().is_none());
        assert_eq!(fx.repo.get("codex").unwrap(), None);
        assert!(!codex::config_path(&fx.codex_home).exists());
    }

    #[tokio::test]
    async fn skip_check_stores_unverified_credentials() {
        let mut fx = Fixture::new();
        fx.credentials("tester@example.com", "unchecked");
        let mut args = args(ClientKind::Codex);
        args.skip_check = true;
        args.yes = true;
        args.profile = Some("codex-ci".into());
        fx.connect(&args).await.unwrap();
        assert!(fx.store.load("codex-ci").unwrap().is_some());
        assert!(fx.ui.questions.is_empty());
    }

    #[tokio::test]
    async fn claude_flow_reuses_stored_credentials() {
        let mut fx = Fixture::new();
        fx.stored("claude-code");
        fx.ui.answers = [true].into();
        let mut args = args(ClientKind::ClaudeCode);
        args.scope = Scope::Project;
        fx.connect(&args).await.unwrap();
        assert!(fx.ui.prompts.is_empty());
        assert_eq!(
            fx.runner.calls,
            [
                vec!["--version".to_owned()],
                claude::add_args(
                    Scope::Project,
                    &ServerSpec {
                        name: SERVER_NAME.into(),
                        command: TEST_EXE.into(),
                        args: vec!["serve".into(), "--profile".into(), "claude-code".into()],
                    }
                )
            ]
        );
    }

    #[tokio::test]
    async fn claude_entry_with_environment_is_not_replaced() {
        let mut fx = Fixture::new();
        fx.claude_entry(
            "/old/edisglobal-com-mcp",
            serde_json::json!({"RUST_LOG": "s3cr3t"}),
        );
        let mut args = args(ClientKind::ClaudeCode);
        args.yes = true;
        let err = format!("{:#}", fx.connect(&args).await.unwrap_err());
        assert!(err.contains("(RUST_LOG)"), "{err}");
        assert!(!err.contains("s3cr3t"), "{err}");
        assert!(fx.runner.calls.is_empty());
        assert!(fx.ui.prompts.is_empty());
        assert!(fx.store.load("claude-code").unwrap().is_none());
    }

    #[tokio::test]
    async fn claude_entry_with_the_same_command_stays() {
        let mut fx = Fixture::new();
        fx.claude_entry(TEST_EXE, serde_json::json!({}));
        fx.stored("claude-code");
        let mut args = args(ClientKind::ClaudeCode);
        args.yes = true;
        fx.connect(&args).await.unwrap();
        assert!(fx.runner.calls.is_empty());
        assert!(fx.ui.text().contains("already up to date"));
    }

    #[tokio::test]
    async fn codex_rejects_project_scope_and_bad_profiles_before_input() {
        let mut fx = Fixture::new();
        let mut args = args(ClientKind::Codex);
        args.scope = Scope::Project;
        assert!(fx.connect(&args).await.is_err());
        args.scope = Scope::User;
        args.profile = Some("--evil".into());
        assert!(fx.connect(&args).await.is_err());
        assert!(fx.ui.output.is_empty() && fx.ui.prompts.is_empty());
    }
}

//! `edisglobal-com-mcp auth` — учётные данные профилей.
//!
//! Email и пароль кабинета вводятся только здесь и в `connect` (пароль — скрытым вводом) и
//! хранятся только в системном хранилище. Команды, которая печатает пароль, нет и быть не
//! должно; email тоже не печатается.

use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use clap::Subcommand;
use edisglobal_com_api::EdisError;
use edisglobal_com_api::credentials::{
    CredentialStore, EdisCredentials, InMemoryStore, KEYRING_SERVICE, KeyringStore,
    credentials_account,
};
use edisglobal_com_mcp_core::{ToolRegistry, access_name};
use mcp_kit::ProfileConfig;
use mcp_kit::approval::{self, ApprovalError, ApprovalStore};

use crate::cli::serve::{Endpoints, api_level, approval_text, check_config, edis_client};
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, ProfileRepo, validate_profile_name};
use crate::ui::{TerminalUi, Ui};

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Show whether credentials are stored for the profile, and the settings the server would
    /// start with.
    ///
    /// The email and the password are never printed. Exits with an error when the server
    /// cannot start with the settings.
    Status {
        /// Profile name.
        #[arg(long, default_value = DEFAULT_PROFILE)]
        profile: String,
    },
    /// Store the EDIS cabinet email and password for the profile (the password with hidden
    /// input) without registering any MCP client.
    ///
    /// Replaces the stored credentials if there are any. The credentials are checked with a
    /// sign-in to EDIS first. Creates the profile (read-only) if it does not exist and never
    /// changes the settings of an existing one.
    Login {
        /// Profile name.
        #[arg(long, default_value = DEFAULT_PROFILE)]
        profile: String,
        /// Store the credentials without signing in to EDIS.
        #[arg(long)]
        skip_check: bool,
    },
    /// Remove the stored credentials of the profile from the system credential store.
    Logout {
        /// Profile name.
        #[arg(long, default_value = DEFAULT_PROFILE)]
        profile: String,
        /// Also remove the profile: its settings in profiles.toml and its approved access.
        #[arg(long)]
        forget: bool,
    },
}

pub async fn run(command: AuthCommand) -> anyhow::Result<()> {
    let store = KeyringStore;
    let repo = ProfileRepo::open_default()?;
    let approvals = approval::platform_store(EXE_STEM);
    let mut ui = TerminalUi;
    match command {
        AuthCommand::Status { profile } => {
            status(&store, &repo, approvals.as_deref(), &mut ui, &profile)
        }
        AuthCommand::Login {
            profile,
            skip_check,
        } => {
            let verifier = EdisVerifier::default();
            let verifier = (!skip_check).then_some(&verifier);
            login(&store, &repo, verifier, &mut ui, &profile).await
        }
        AuthCommand::Logout { profile, forget } => logout(
            &store,
            &repo,
            approvals.as_deref(),
            &mut ui,
            &profile,
            forget,
        ),
    }
}

/// Проверка учётных данных входом в EDIS.
pub trait CredentialVerifier {
    /// Входит с учётными данными; ответ — что видно аккаунту (без секретов).
    fn verify(&self, credentials: &EdisCredentials)
    -> impl Future<Output = anyhow::Result<String>>;
}

/// Вход в настоящий кабинет EDIS: запрос сессий (auth) с учётными данными из памяти.
#[derive(Debug, Default)]
pub struct EdisVerifier {
    pub endpoints: Endpoints,
}

impl CredentialVerifier for EdisVerifier {
    async fn verify(&self, credentials: &EdisCredentials) -> anyhow::Result<String> {
        let store = InMemoryStore::new();
        // Профиль проверки существует только в памяти этой проверки.
        const CHECK_PROFILE: &str = "check";
        store.save(CHECK_PROFILE, credentials)?;
        let client = edis_client(
            &self.endpoints,
            Arc::new(store),
            CHECK_PROFILE,
            &ProfileConfig::default(),
        )?;
        match client.refresh_sessions().await {
            Ok(sessions) => Ok(format!("{} active VPS", sessions.len())),
            // Вход прошёл, но VPS нет: Management API работает только с VPS, Order API —
            // и без них.
            Err(EdisError::NoVps) => Ok("no active VPS (the Order API still works)".to_owned()),
            Err(err) => Err(anyhow!("the sign-in to EDIS failed: {err}")),
        }
    }
}

/// Спрашивает email (видимый ввод) и пароль (скрытый ввод). Общий шаг `connect` и
/// `auth login`.
pub fn prompt_credentials(ui: &mut dyn Ui, profile: &str) -> anyhow::Result<EdisCredentials> {
    ui.say(&format!(
        "Enter the EDIS Global client portal email and password for profile `{profile}`. \
         API access must be enabled in the client portal."
    ));
    let email = ui.ask("Email: ").context("failed to read the email")?;
    let email = email.trim();
    if email.is_empty() || !email.contains('@') {
        bail!("that does not look like an email; nothing was stored");
    }
    let password = ui
        .read_password("Password (input is hidden): ")
        .context("failed to read the password")?;
    if password.is_empty() {
        bail!("empty password; nothing was stored");
    }
    Ok(EdisCredentials::new(email, password))
}

/// Проверяет (если есть `verifier`) и сохраняет учётные данные.
pub async fn check_and_store<V: CredentialVerifier>(
    store: &dyn CredentialStore,
    verifier: Option<&V>,
    ui: &mut dyn Ui,
    profile: &str,
    credentials: &EdisCredentials,
) -> anyhow::Result<()> {
    match verifier {
        Some(verifier) => {
            let seen = verifier.verify(credentials).await?;
            ui.say(&format!("Signed in to EDIS Global: {seen}."));
        }
        None => ui.say("Skipping the sign-in check (--skip-check)."),
    }
    store.save(profile, credentials)?;
    ui.say(&format!(
        "Credentials saved in the system credential store (service `{KEYRING_SERVICE}`, \
         account `{}`).",
        credentials_account(profile)
    ));
    Ok(())
}

pub async fn login<V: CredentialVerifier>(
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    verifier: Option<&V>,
    ui: &mut dyn Ui,
    profile: &str,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    // Файл профилей проверяется до ввода: с повреждённым файлом сохранять нечего.
    repo.list()?;
    let credentials = prompt_credentials(ui, profile)?;
    check_and_store(store, verifier, ui, profile, &credentials).await?;
    if repo.ensure(profile, None)? {
        ui.say(&format!(
            "Profile `{profile}` created in {} (read-only).",
            repo.path().display()
        ));
    }
    ui.say(&format!(
        "Register the server in an MCP client with `{EXE_STEM} connect claude-code --profile \
         {profile}` (or `codex`); change the access in `{EXE_STEM} ui`."
    ));
    Ok(())
}

/// Состояние профиля: учётные данные (без значений) и настройки, с которыми запустится
/// сервер. Настройки, с которыми он не запустится, — ошибка; отсутствие учётных данных — нет.
pub fn status(
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    ui: &mut dyn Ui,
    profile: &str,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    let saved = repo.get(profile)?;
    let credentials = match store.load(profile) {
        Ok(Some(_)) => {
            format!("stored in the system credential store (service `{KEYRING_SERVICE}`)")
        }
        Ok(None) => format!("not found: run `{EXE_STEM} auth login --profile {profile}`"),
        Err(err) => format!("cannot read the credential store: {err}"),
    };
    ui.say(&format!("Profile:      {profile}"));
    ui.say(&format!("Credentials:  {credentials}"));
    let found = saved.is_some();
    let settings = saved.unwrap_or_default();
    ui.say(&format!(
        "Client:       {}",
        settings.client.as_deref().unwrap_or("-")
    ));
    if !found {
        ui.say("Settings:     none saved (defaults)");
    }
    let config = settings.config();
    let mut problems = Vec::new();
    match approval::verify(approvals, profile, &config.access) {
        Ok(verified) => {
            ui.say(&format!(
                "Access:       {} (configured: {}; approval: {})",
                access_name(api_level(verified.effective.level)),
                config.access.summary(),
                approval_text(&verified.state)
            ));
            let mut effective = config.clone();
            effective.access = verified.effective;
            match check_config(&effective) {
                Ok(options) => match ToolRegistry::new(&options) {
                    Ok(registry) => {
                        ui.say(&format!(
                            "Toolsets:     {}{}",
                            registry.enabled_toolsets().join(", "),
                            if registry.is_dynamic() {
                                " (on demand)"
                            } else {
                                ""
                            }
                        ));
                        ui.say(&format!("Tools:        {}", registry.len()));
                    }
                    Err(err) => problems.push(err),
                },
                Err(err) => problems.push(format!("{err:#}")),
            }
        }
        Err(err) => problems.push(err.to_string()),
    }
    ui.say(&format!("Profiles:     {}", repo.path().display()));
    if !problems.is_empty() {
        bail!(
            "the server cannot start with the settings of profile `{profile}`: {}. Fix them in \
             `{EXE_STEM} ui`",
            problems.join("; ")
        );
    }
    ui.say(&format!("Change the settings in `{EXE_STEM} ui`."));
    Ok(())
}

/// Удаляет учётные данные; с `forget` — ещё профиль и его одобренные права
/// ([`approval::forget_with`]: одобрение — первым).
pub fn logout(
    store: &dyn CredentialStore,
    repo: &ProfileRepo,
    approvals: Option<&dyn ApprovalStore>,
    ui: &mut dyn Ui,
    profile: &str,
    forget: bool,
) -> anyhow::Result<()> {
    validate_profile_name(profile)?;
    if !forget {
        return remove_credentials(store, ui, profile);
    }
    let removed = approval::forget_with(approvals, profile, || -> anyhow::Result<()> {
        remove_credentials(store, ui, profile)?;
        if repo.remove(profile)? {
            ui.say(&format!(
                "Profile `{profile}` removed from {}. The MCP client config still references \
                 it; remove the `edisglobal-com` server there if you no longer need it.",
                repo.path().display()
            ));
        } else {
            ui.say(&format!("Profile `{profile}` has no saved settings."));
        }
        Ok(())
    });
    removed.map_err(|err| {
        if err.is::<ApprovalError>() {
            err.context(format!(
                "cannot remove the approved access of profile `{profile}`; nothing was removed, \
                 run the command again"
            ))
        } else {
            err
        }
    })
}

fn remove_credentials(
    store: &dyn CredentialStore,
    ui: &mut dyn Ui,
    profile: &str,
) -> anyhow::Result<()> {
    if store.load(profile)?.is_none() {
        ui.say(&format!("No credentials stored for profile `{profile}`."));
        return Ok(());
    }
    store.delete(profile)?;
    ui.say(&format!(
        "Credentials of profile `{profile}` removed from the system credential store."
    ));
    Ok(())
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// Проверка без сети: верны только учётные данные с паролем `valid_password`.
    #[derive(Debug)]
    pub struct FakeVerifier {
        pub valid_password: String,
    }

    impl CredentialVerifier for FakeVerifier {
        async fn verify(&self, credentials: &EdisCredentials) -> anyhow::Result<String> {
            if credentials.password() == self.valid_password {
                Ok("2 active VPS".to_owned())
            } else {
                bail!("the sign-in to EDIS failed: rejected")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mcp_kit::approval::testing::MemoryStore as MemoryApprovals;
    use mcp_kit::{AccessLevel, ProfileAccess};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::testing::FakeVerifier;
    use super::*;
    use crate::profiles::Profile;
    use crate::ui::testing::ScriptedUi;

    const PASSWORD: &str = "test-password-LEAKCHECK-1";

    fn scripted(email: &str, password: &str) -> ScriptedUi {
        ScriptedUi {
            inputs: [email.to_owned()].into(),
            passwords: [password.to_owned()].into(),
            ..ScriptedUi::default()
        }
    }

    fn verifier() -> FakeVerifier {
        FakeVerifier {
            valid_password: PASSWORD.into(),
        }
    }

    #[tokio::test]
    async fn login_checks_stores_and_creates_a_read_only_profile() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let store = InMemoryStore::new();
        let mut ui = scripted("tester@example.com", PASSWORD);
        login(&store, &repo, Some(&verifier()), &mut ui, "work")
            .await
            .unwrap();
        let saved = store.load("work").unwrap().unwrap();
        assert_eq!(saved.email(), "tester@example.com");
        assert!(repo.get("work").unwrap().unwrap().access.is_read_only());
        let text = ui.text();
        assert!(text.contains("2 active VPS"), "{text}");
        assert!(!text.contains(PASSWORD), "{text}");
        assert!(!text.contains("tester@example.com"), "{text}");

        // Существующий профиль не меняется.
        let writer = Profile {
            access: ProfileAccess::new(AccessLevel::Write, Vec::new()),
            ..Profile::default()
        };
        repo.upsert("work", writer.clone()).unwrap();
        let mut ui = scripted("other@example.com", PASSWORD);
        login(&store, &repo, Some(&verifier()), &mut ui, "work")
            .await
            .unwrap();
        assert_eq!(repo.get("work").unwrap().unwrap(), writer);
        assert_eq!(
            store.load("work").unwrap().unwrap().email(),
            "other@example.com"
        );
    }

    #[tokio::test]
    async fn rejected_or_bad_input_stores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let store = InMemoryStore::new();
        let mut ui = scripted("tester@example.com", "wrong");
        let err = login(&store, &repo, Some(&verifier()), &mut ui, "work")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("rejected"), "{err}");
        let mut ui = scripted("not-an-email", PASSWORD);
        assert!(
            login(&store, &repo, Some(&verifier()), &mut ui, "work")
                .await
                .is_err()
        );
        let mut ui = scripted("tester@example.com", "");
        assert!(
            login(&store, &repo, Some(&verifier()), &mut ui, "work")
                .await
                .is_err()
        );
        assert!(store.load("work").unwrap().is_none());
        assert!(repo.list().unwrap().is_empty());
        // Без проверки сохраняется как есть.
        let mut ui = scripted("tester@example.com", "unchecked");
        login::<FakeVerifier>(&store, &repo, None, &mut ui, "work")
            .await
            .unwrap();
        assert!(ui.text().contains("--skip-check"));
        assert!(store.load("work").unwrap().is_some());
    }

    #[tokio::test]
    async fn edis_verifier_signs_in() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(edisglobal_com_api::spec::AUTH_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {}})))
            .mount(&api)
            .await;
        let verifier = EdisVerifier {
            endpoints: Endpoints {
                session: api.uri(),
                order: api.uri(),
            },
        };
        let seen = verifier
            .verify(&EdisCredentials::new("tester@example.com", PASSWORD))
            .await
            .unwrap();
        assert!(seen.contains("no active VPS"), "{seen}");
    }

    #[test]
    fn status_shows_settings_without_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let store = InMemoryStore::new();
        store
            .save(
                "work",
                &EdisCredentials::new("tester@example.com", PASSWORD),
            )
            .unwrap();
        repo.upsert(
            "work",
            Profile {
                access: ProfileAccess::new(AccessLevel::Write, Vec::new()),
                toolsets: vec!["power".into()],
                ..Profile::default()
            },
        )
        .unwrap();
        let approvals = MemoryApprovals::default();
        let mut ui = ScriptedUi::default();
        status(&store, &repo, Some(&approvals), &mut ui, "work").unwrap();
        let text = ui.text();
        assert!(
            text.contains("stored in the system credential store"),
            "{text}"
        );
        assert!(text.contains("Access:       read-only"), "{text}");
        assert!(text.contains("not approved"), "{text}");
        assert!(text.contains("Toolsets:     power"), "{text}");
        assert!(
            !text.contains(PASSWORD) && !text.contains("tester@"),
            "{text}"
        );

        repo.upsert(
            "broken",
            Profile {
                toolsets: vec!["nope".into()],
                ..Profile::default()
            },
        )
        .unwrap();
        let mut ui = ScriptedUi::default();
        let err = status(&store, &repo, None, &mut ui, "broken").unwrap_err();
        assert!(err.to_string().contains("unknown toolset"), "{err}");
    }

    #[test]
    fn logout_and_forget() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let store = InMemoryStore::new();
        let approvals = MemoryApprovals::default();
        store
            .save(
                "work",
                &EdisCredentials::new("tester@example.com", PASSWORD),
            )
            .unwrap();
        repo.ensure("work", None).unwrap();
        let mut ui = ScriptedUi::default();
        logout(&store, &repo, Some(&approvals), &mut ui, "work", false).unwrap();
        assert!(store.load("work").unwrap().is_none());
        assert!(repo.get("work").unwrap().is_some());
        logout(&store, &repo, Some(&approvals), &mut ui, "work", true).unwrap();
        assert!(repo.get("work").unwrap().is_none());
        assert!(ui.text().contains("No credentials stored"), "{}", ui.text());
    }
}

//! `edisglobal-com-mcp serve` — запуск MCP-сервера через stdio.
//!
//! stdout занят протоколом MCP, всё остальное (логи, ошибки запуска) — только в stderr.
//! Параметр один — профиль. Учётные данные берутся из системного хранилища по профилю,
//! остальное — настройки профиля, которые меняет `edisglobal-com-mcp ui`. Права на macOS
//! действуют, только если их одобрил владелец ([`mcp_kit::approval`]). Сборка сервера
//! ([`Setup`]) общая со `call` и `ui`, проверка настроек ([`check_config`]) — с `ui` и
//! `auth status`.
//!
//! Учётные данные при старте не проверяются: вход происходит при первом вызове
//! инструмента, а вызов без учётных данных возвращает `isError` с подсказкой про
//! `auth login`. Адреса EDIS (session и order) берутся из снимка спецификации; kvm-хост
//! клиент всегда берёт из сессии.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use clap::Args;
use edisglobal_com_api::EdisClient;
use edisglobal_com_api::credentials::{CredentialStore, KeyringStore};
use edisglobal_com_api::spec::{AccessLevel, Api, base_url};
use edisglobal_com_mcp_core::{
    EdisServer, FilePolicy, JqRunner, ServerOptions, ToolRegistry, normalize_toolsets,
};
use mcp_kit::ProfileConfig;
use mcp_kit::approval::{self, ApprovalState, ApprovalStore};
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use tracing_subscriber::EnvFilter;

use crate::cli::jq_worker;
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, Profile, ProfileRepo};

/// Переменная с фильтром логов; действует, если он не задан в настройках.
pub const LOG_ENV: &str = "EDISGLOBAL_COM_MCP_LOG";
/// Фильтр логов, если его не задают ни настройки, ни [`LOG_ENV`], ни `RUST_LOG`.
pub const DEFAULT_LOG_LEVEL: &str = "warn";

#[derive(Debug, Args)]
#[command(after_help = "\
The server takes the EDIS email and password of the profile from the system credential store \
(store them with `edisglobal-com-mcp auth login` or `edisglobal-com-mcp connect`) and the \
settings of the profile from profiles.toml. The settings are changed only in \
`edisglobal-com-mcp ui` and take effect after the MCP client restarts; \
`edisglobal-com-mcp auth status` shows them.

Access: a new profile is read-only. The access level and the extra directories for local files \
are protected: on macOS they take effect only after the owner approved them on this Mac (`ui` \
asks for Touch ID or the macOS password). Without the approval the server runs read-only and \
says so in stderr. Tools above the access level are not registered.

Toolsets: without a choice in the profile all toolsets are enabled (see `edisglobal-com-mcp \
toolsets`). With toolsets on demand the server starts with only `api_search`, `api_request`, \
`list_toolsets`, `enable_toolset` and `disable_toolset`, plus the toolsets chosen in the \
profile; the agent enables toolsets and the client is notified that the tool list changed.

Local files: file arguments of tools (`file`, `save_to`) must be inside the server's working \
directory (unless it is the filesystem root or the home directory), the system temp directory, \
or an extra directory of the profile.

Logs go to stderr (stdout carries the MCP protocol). The filter comes from the settings, \
otherwise from EDISGLOBAL_COM_MCP_LOG, otherwise from RUST_LOG, otherwise it is `warn`.")]
pub struct ServeArgs {
    /// Profile with the credentials and the settings of the server [default: default].
    #[arg(long)]
    pub profile: Option<String>,
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    let profile = args.profile.as_deref().unwrap_or(DEFAULT_PROFILE);
    let setup = Setup::start(profile, Caller::Agent)?;
    tracing::info!(
        profile,
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        dynamic_toolsets = setup.options.dynamic_toolsets,
        roots = %setup.files.describe_roots(),
        "запуск MCP-сервера EDIS Global"
    );
    let running = setup
        .server()?
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

/// Фильтр логов: из настроек, иначе [`LOG_ENV`], иначе `RUST_LOG`, иначе
/// [`DEFAULT_LOG_LEVEL`].
fn log_filter(level: Option<&str>) -> anyhow::Result<EnvFilter> {
    match level {
        Some(level) => {
            EnvFilter::try_new(level).map_err(|err| anyhow!("invalid `log_level` `{level}`: {err}"))
        }
        None => Ok(EnvFilter::try_from_env(LOG_ENV)
            .or_else(|_| EnvFilter::try_from_default_env())
            .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_LEVEL))),
    }
}

/// Логи — только в stderr: stdout занят протоколом MCP. `level` — фильтр из настроек.
pub fn init_logging(level: Option<&str>) -> anyhow::Result<()> {
    // Повторная инициализация (тесты) не ошибка: остаётся первый подписчик.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(log_filter(level)?)
        .try_init();
    Ok(())
}

/// Выбранные наборы; ничего не выбрано — все (`None`).
fn selected_toolsets(toolsets: &[String]) -> anyhow::Result<Option<Vec<String>>> {
    let toolsets = normalize_toolsets(toolsets).map_err(|err| anyhow!(err))?;
    Ok((!toolsets.is_empty()).then_some(toolsets))
}

/// Настройки ядра по настройкам профиля. Здесь все проверки, от которых зависит запуск,
/// кроме прав и учётных данных: файл профилей могли изменить руками.
fn server_options(config: &ProfileConfig) -> anyhow::Result<ServerOptions> {
    config.validate().map_err(|err| anyhow!(err))?;
    if !config.tools_file.is_empty() {
        return Err(anyhow!(
            "custom tools files are not supported by {EXE_STEM}; remove them from the profile"
        ));
    }
    log_filter(config.limits.log_level.as_deref())?;
    Ok(ServerOptions {
        max_access: api_level(config.access.level),
        toolsets: selected_toolsets(&config.toolsets)?,
        dynamic_toolsets: config.dynamic_toolsets,
        ..ServerOptions::default()
    })
}

/// Проверяет настройки профиля так же, как запуск сервера. Без учётных данных, сети и
/// одобрения. Возвращает настройки ядра.
pub fn check_config(config: &ProfileConfig) -> anyhow::Result<ServerOptions> {
    let access = config.access.canonicalized()?;
    FilePolicy::new(&access.allow_path).map_err(|err| anyhow!(err))?;
    let options = server_options(config)?;
    ToolRegistry::new(&options).map_err(|err| anyhow!(err))?;
    Ok(options)
}

/// Адреса сущностей кабинета: из снимка, в тестах — адрес заглушки.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub session: String,
    pub order: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            session: base_url(Api::Session).to_owned(),
            order: base_url(Api::Order).to_owned(),
        }
    }
}

/// Клиент кабинета профиля.
pub fn edis_client(
    endpoints: &Endpoints,
    store: Arc<dyn CredentialStore>,
    profile: &str,
    config: &ProfileConfig,
) -> anyhow::Result<EdisClient> {
    let client = EdisClient::new(
        endpoints
            .session
            .parse()
            .context("invalid session API address")?,
        endpoints
            .order
            .parse()
            .context("invalid order API address")?,
        store,
        profile.to_owned(),
        config.limits.response_bytes(),
    )
    .map_err(|err| anyhow!("cannot create the EDIS client: {err}"))?;
    Ok(client.with_timeout(Duration::from_secs(config.limits.timeout_secs())))
}

/// Кто вызывает инструменты: от этого зависят наборы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// MCP-клиент (`serve`): наборы как в профиле, в том числе по запросу.
    Agent,
    /// Человек (`call`, `ui`): включать наборы по запросу некому
    /// ([`ProfileConfig::console_toolsets`]).
    Console,
}

/// Всё, из чего собирается сервер профиля: настройки ядра, политика файлов, клиент EDIS.
/// Общая сборка для `serve`, `call` и `ui`.
pub struct Setup {
    pub options: ServerOptions,
    pub files: FilePolicy,
    pub client: EdisClient,
    /// Предупреждения для stderr: права профиля урезаны до одобренных (macOS).
    pub warnings: Vec<String>,
}

impl Setup {
    /// Начало `serve` и `call`: настройки профиля, логи по ним, сборка сервера и
    /// предупреждения в stderr.
    pub fn start(profile: &str, caller: Caller) -> anyhow::Result<Self> {
        let repo = ProfileRepo::open_default()?;
        let settings = repo.settings(profile)?;
        init_logging(settings.log_level.as_deref()).with_context(|| settings_error(profile))?;
        let approvals = approval::platform_store(EXE_STEM);
        let setup = Self::load(
            profile,
            &settings,
            caller,
            Arc::new(KeyringStore),
            approvals.as_deref(),
            &Endpoints::default(),
        )?;
        for warning in &setup.warnings {
            eprintln!("{EXE_STEM}: {warning}");
        }
        Ok(setup)
    }

    /// Собирает сервер профиля `profile` с настройками `settings`: одобренные права — из
    /// `approvals` (`None` — платформа без одобрения), учётные данные — из `store` (читаются
    /// при первом вызове).
    pub fn load(
        profile: &str,
        settings: &Profile,
        caller: Caller,
        store: Arc<dyn CredentialStore>,
        approvals: Option<&dyn ApprovalStore>,
        endpoints: &Endpoints,
    ) -> anyhow::Result<Self> {
        let invalid = || settings_error(profile);
        let mut config = settings.config();
        let verified =
            approval::verify(approvals, profile, &config.access).with_context(invalid)?;
        let warnings = verified.warning(EXE_STEM, profile).into_iter().collect();
        // Дальше действуют только одобренные права.
        config.access = verified.effective;
        let files = FilePolicy::with_defaults(&config.access.allow_path)
            .map_err(|err| anyhow!(err))
            .with_context(invalid)?;
        let mut options = server_options(&config).with_context(invalid)?;
        if caller == Caller::Console {
            options.toolsets = selected_toolsets(&config.console_toolsets())?;
            options.dynamic_toolsets = false;
        }
        options.profile = Some(profile.to_owned());
        // Фильтры `jq` запускает та же версия бинарника, что и сервер.
        options.jq = jq_runner(std::env::current_exe().ok().as_deref());
        let client = edis_client(endpoints, store, profile, &config)?;
        Ok(Self {
            options,
            files,
            client,
            warnings,
        })
    }

    /// Сервер MCP с этими настройками.
    pub fn server(self) -> anyhow::Result<EdisServer> {
        EdisServer::new(self.client, self.options, self.files).map_err(|err| anyhow!(err))
    }
}

/// Что делать, если сервер не запускается из-за настроек профиля.
fn settings_error(profile: &str) -> String {
    format!(
        "the server cannot start with the settings of profile `{profile}`; check them in \
         `{EXE_STEM} ui`"
    )
}

/// Уровень доступа ядра по уровню из `mcp-kit`.
pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

/// Состояние одобрения прав для `auth status`.
pub fn approval_text(state: &ApprovalState) -> String {
    match state {
        ApprovalState::NotRequired => "not used on this platform".to_owned(),
        ApprovalState::ReadOnly => "not needed (read-only)".to_owned(),
        ApprovalState::Approved => "approved on this Mac".to_owned(),
        ApprovalState::Missing => "not approved on this Mac".to_owned(),
        ApprovalState::Exceeds { approved } => {
            format!("only `{}` is approved on this Mac", approved.summary())
        }
        ApprovalState::Unavailable(reason) => format!("cannot read the keychain: {reason}"),
    }
}

/// Как выполнять фильтры `jq`: в дочернем процессе этого же бинарника; если путь к нему
/// неизвестен — в процессе сервера.
fn jq_runner(executable: Option<&Path>) -> JqRunner {
    match executable {
        Some(path) => JqRunner::subprocess(path, [jq_worker::SUBCOMMAND]),
        None => {
            tracing::warn!(
                "не удалось определить путь к бинарнику: фильтры jq выполняются в процессе сервера"
            );
            JqRunner::in_process()
        }
    }
}

#[cfg(test)]
mod tests {
    use edisglobal_com_api::InMemoryStore;
    use mcp_kit::approval::testing::MemoryStore as MemoryApprovals;
    use mcp_kit::{AccessLevel as KitLevel, ProfileAccess};

    use super::*;

    fn load(settings: &Profile, approvals: Option<&dyn ApprovalStore>) -> anyhow::Result<Setup> {
        Setup::load(
            "work",
            settings,
            Caller::Agent,
            Arc::new(InMemoryStore::new()),
            approvals,
            &Endpoints::default(),
        )
    }

    #[test]
    fn default_profile_is_read_only_with_all_toolsets() {
        let setup = load(&Profile::default(), None).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert!(setup.options.toolsets.is_none());
        assert_eq!(setup.options.profile.as_deref(), Some("work"));
        assert!(setup.warnings.is_empty());
    }

    #[test]
    fn unapproved_access_is_cut_to_read_only() {
        let settings = Profile {
            access: ProfileAccess::new(KitLevel::Destructive, Vec::new()),
            ..Profile::default()
        };
        let approvals = MemoryApprovals::default();
        let setup = load(&settings, Some(&approvals)).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(setup.warnings.len(), 1, "{:?}", setup.warnings);
        // Без хранилища одобрений (Linux, Windows) права действуют как записаны.
        let setup = load(&settings, None).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Destructive);
    }

    #[test]
    fn console_enables_every_toolset_on_demand() {
        let settings = Profile {
            toolsets: vec!["dns".into()],
            dynamic_toolsets: true,
            ..Profile::default()
        };
        let agent = load(&settings, None).unwrap();
        assert!(agent.options.dynamic_toolsets);
        assert_eq!(
            agent.options.toolsets.as_deref(),
            Some(&["dns".to_owned()][..])
        );
        let console = Setup::load(
            "work",
            &settings,
            Caller::Console,
            Arc::new(InMemoryStore::new()),
            None,
            &Endpoints::default(),
        )
        .unwrap();
        assert!(!console.options.dynamic_toolsets);
        assert_eq!(
            console.options.toolsets.map(|t| t.len()),
            Some(edisglobal_com_api::spec::toolsets().len())
        );
    }

    #[test]
    fn bad_settings_are_reported() {
        let mut config = ProfileConfig {
            toolsets: vec!["nope".into()],
            ..ProfileConfig::default()
        };
        let err = check_config(&config).unwrap_err().to_string();
        assert!(err.contains("unknown toolset `nope`"), "{err}");
        config.toolsets.clear();
        config.tools_file = vec![std::env::temp_dir().join("tools.toml")];
        let err = check_config(&config).unwrap_err().to_string();
        assert!(
            err.contains("custom tools files are not supported"),
            "{err}"
        );
        config.tools_file.clear();
        config.limits.log_level = Some("[".into());
        assert!(check_config(&config).is_err());
        config.limits.log_level = None;
        check_config(&config).unwrap();
    }

    #[test]
    fn all_toolsets_name_matches_mcp_kit() {
        assert_eq!(
            edisglobal_com_mcp_core::ALL_TOOLSETS,
            mcp_kit::settings::ALL_TOOLSETS
        );
    }
}

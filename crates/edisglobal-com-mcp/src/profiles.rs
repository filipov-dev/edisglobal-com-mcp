//! Профили: настройки в `profiles.toml` каталога конфигурации, учётные данные — в системном
//! хранилище под именем профиля (`edisglobal_com_api::credentials`).
//!
//! В файле профилей нет секретов. Формат совместим с версиями до 0.2.0: таблица
//! `[profiles.<имя>]` с правами `access` ([`mcp_kit::ProfileAccess`]) и наборами `toolsets`;
//! новые поля (наборы по запросу, пределы, клиент) необязательны и не записываются, пока не
//! заданы. Настройки сервера меняет `edisglobal-com-mcp ui`; `auth login` и `connect` создают
//! профиль с настройками по умолчанию (только чтение) и настройки существующего не трогают.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use mcp_kit::settings::Limits;
use mcp_kit::{ProfileAccess, ProfileConfig};
use serde::{Deserialize, Serialize};

/// Переменная окружения, которая переопределяет каталог конфигурации (нужна для тестов).
pub const CONFIG_DIR_ENV: &str = "EDISGLOBAL_COM_MCP_CONFIG_DIR";

/// Имя файла профилей в каталоге конфигурации.
pub const PROFILES_FILE: &str = "profiles.toml";

/// Профиль по умолчанию.
pub const DEFAULT_PROFILE: &str = "default";

/// Переменная окружения с профилем для `call` (`serve` её не читает).
pub const PROFILE_ENV: &str = "EDISGLOBAL_COM_MCP_PROFILE";

/// Максимальная длина имени профиля.
const MAX_PROFILE_LEN: usize = 64;

/// Каталог конфигурации: переменная окружения или стандартный каталог настроек ОС (как до
/// версии 0.2.0, чтобы прежний `profiles.toml` читался без переноса).
pub fn config_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV).filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    dirs::config_dir()
        .map(|dir| dir.join("edisglobal-com-mcp"))
        .context("cannot determine the user configuration directory")
}

/// Проверяет имя профиля: непустое, короткое, только ASCII-буквы, цифры, `-` и `_`. Имя
/// попадает в аргументы команд MCP-клиентов, ключи TOML и имя записи хранилища.
pub fn validate_profile_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() {
        bail!("profile name must not be empty");
    }
    if name.len() > MAX_PROFILE_LEN {
        bail!("profile name is too long (max {MAX_PROFILE_LEN} bytes)");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || name.starts_with('-')
    {
        bail!(
            "invalid profile `{name}`: a profile name may contain ASCII letters, digits, `-` and \
             `_` only and must not start with `-`"
        );
    }
    Ok(())
}

/// Настройки одного профиля. Секретов здесь нет.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    /// MCP-клиент, в котором `connect` зарегистрировал профиль (`claude-code`, `codex`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// Права профиля: уровень доступа и каталоги `allow_path`. На macOS права сверх чтения
    /// действуют только после одобрения владельцем.
    pub access: ProfileAccess,
    /// Включённые наборы инструментов; пусто — все.
    pub toolsets: Vec<String>,
    /// Наборы инструментов включает агент, по запросу.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dynamic_toolsets: bool,
    /// Таймаут одного запроса к EDIS, секунды.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Наибольший размер ответа агенту, байты.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_response_bytes: Option<usize>,
    /// Фильтр логов в stderr.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_level: Option<String>,
}

impl Profile {
    /// Настройки сервера в общем формате mcp-kit. Пользовательских инструментов у сервера
    /// нет, поэтому `tools_file` всегда пуст.
    pub fn config(&self) -> ProfileConfig {
        ProfileConfig {
            access: self.access.clone(),
            toolsets: self.toolsets.clone(),
            dynamic_toolsets: self.dynamic_toolsets,
            tools_file: Vec::new(),
            limits: Limits {
                timeout: self.timeout,
                max_response_bytes: self.max_response_bytes,
                log_level: self.log_level.clone(),
            },
        }
    }

    /// Записывает настройки сервера. Остальное (`client`) не меняется.
    pub fn set_config(&mut self, config: &ProfileConfig) {
        self.access = config.access.clone();
        self.toolsets = config.toolsets.clone();
        self.dynamic_toolsets = config.dynamic_toolsets;
        self.timeout = config.limits.timeout;
        self.max_response_bytes = config.limits.max_response_bytes;
        self.log_level = config.limits.log_level.clone();
    }
}

/// Содержимое `profiles.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProfilesDocument {
    profiles: BTreeMap<String, Profile>,
}

/// Файл профилей.
#[derive(Debug, Clone)]
pub struct ProfileRepo {
    path: PathBuf,
}

impl ProfileRepo {
    /// Файл профилей в каталоге `dir`.
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        Self {
            path: dir.as_ref().join(PROFILES_FILE),
        }
    }

    /// Файл профилей в каталоге конфигурации пользователя.
    pub fn open_default() -> anyhow::Result<Self> {
        Ok(Self::in_dir(config_dir()?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> anyhow::Result<ProfilesDocument> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ProfilesDocument::default());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("cannot read {}", self.path.display()));
            }
        };
        toml::from_str(&text).with_context(|| format!("cannot parse {}", self.path.display()))
    }

    /// Пишет файл через временный рядом и переименование: обрыв не оставляет полупустой
    /// `profiles.toml`. Комментарии файла не сохраняются.
    fn save(&self, document: &ProfilesDocument) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(document).context("cannot serialize profiles")?;
        let tmp = self.path.with_extension("toml.tmp");
        fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("cannot write {}", self.path.display()))
    }

    /// Настройки профиля, если он есть в файле.
    pub fn get(&self, name: &str) -> anyhow::Result<Option<Profile>> {
        Ok(self.load()?.profiles.remove(name))
    }

    /// Настройки профиля `name`; профиля нет в файле — настройки по умолчанию (только
    /// чтение, все наборы). Файл при этом не меняется.
    pub fn settings(&self, name: &str) -> anyhow::Result<Profile> {
        validate_profile_name(name)?;
        Ok(self.get(name)?.unwrap_or_default())
    }

    /// Все профили файла по имени.
    pub fn list(&self) -> anyhow::Result<BTreeMap<String, Profile>> {
        Ok(self.load()?.profiles)
    }

    /// Создаёт или заменяет профиль.
    pub fn upsert(&self, name: &str, profile: Profile) -> anyhow::Result<()> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        document.profiles.insert(name.to_owned(), profile);
        self.save(&document)
    }

    /// Создаёт профиль с настройками по умолчанию, если его нет. Возвращает `true`, если
    /// профиль создан. `client` записывается только в новый профиль или в профиль без него.
    pub fn ensure(&self, name: &str, client: Option<&str>) -> anyhow::Result<bool> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        let created = !document.profiles.contains_key(name);
        let profile = document.profiles.entry(name.to_owned()).or_default();
        let set_client = client.is_some() && profile.client.is_none();
        if set_client {
            profile.client = client.map(str::to_owned);
        }
        if created || set_client {
            self.save(&document)?;
        }
        Ok(created)
    }

    /// Удаляет профиль. Возвращает `true`, если профиль был.
    pub fn remove(&self, name: &str) -> anyhow::Result<bool> {
        validate_profile_name(name)?;
        let mut document = self.load()?;
        let removed = document.profiles.remove(name).is_some();
        if removed {
            self.save(&document)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use mcp_kit::AccessLevel;

    use super::*;

    #[test]
    fn missing_file_means_read_only_default() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        let settings = repo.settings(DEFAULT_PROFILE).unwrap();
        assert!(settings.access.is_read_only());
        assert!(settings.toolsets.is_empty());
        assert!(repo.list().unwrap().is_empty());
        assert!(!repo.path().exists());
    }

    #[test]
    fn profile_name_rules() {
        assert!(validate_profile_name("default").is_ok());
        assert!(validate_profile_name("ci-agent_2").is_ok());
        for bad in ["", "../evil", "with space", "-flag", "a.b"] {
            assert!(validate_profile_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn unknown_profile_field_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        fs::write(repo.path(), "[profiles.default]\nunknown_field = 1\n").unwrap();
        assert!(repo.list().is_err());
    }

    /// Файл версии 0.1: только `access` и `toolsets`.
    #[test]
    fn reads_profiles_of_version_0_1() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        fs::write(
            repo.path(),
            "[profiles.work]\ntoolsets = [\"order\", \"power\"]\n\n[profiles.work.access]\n\
             level = \"write\"\nallow_path = [\"/tmp/edis\"]\n\n[profiles.aux]\n",
        )
        .unwrap();
        let profiles = repo.list().unwrap();
        assert_eq!(profiles.keys().collect::<Vec<_>>(), ["aux", "work"]);
        let work = &profiles["work"];
        assert_eq!(work.access.level, AccessLevel::Write);
        assert_eq!(work.access.allow_path, [PathBuf::from("/tmp/edis")]);
        let config = work.config();
        assert_eq!(config.toolsets, ["order", "power"]);
        assert!(!config.dynamic_toolsets);
        assert!(config.tools_file.is_empty());
        assert!(profiles["aux"].access.is_read_only());
    }

    #[test]
    fn config_round_trip_keeps_the_file_short() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path());
        assert!(repo.ensure("work", Some("codex")).unwrap());
        assert!(!repo.ensure("work", Some("claude-code")).unwrap());
        let mut profile = repo.get("work").unwrap().unwrap();
        assert_eq!(profile.client.as_deref(), Some("codex"));
        let full = ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Destructive, vec![dir.path().join("files")]),
            toolsets: vec!["dns".into()],
            dynamic_toolsets: true,
            tools_file: Vec::new(),
            limits: Limits {
                timeout: Some(30),
                max_response_bytes: Some(1024),
                log_level: Some("info".into()),
            },
        };
        profile.set_config(&full);
        repo.upsert("work", profile.clone()).unwrap();
        let loaded = repo.get("work").unwrap().unwrap();
        assert_eq!(loaded, profile);
        assert_eq!(loaded.config(), full);
        let text = fs::read_to_string(repo.path()).unwrap();
        for line in [
            "client = \"codex\"",
            "dynamic_toolsets = true",
            "timeout = 30",
            "level = \"destructive\"",
        ] {
            assert!(text.contains(line), "{line}: {text}");
        }

        // Значения по умолчанию в файл не записываются.
        profile.set_config(&ProfileConfig::default());
        repo.upsert("work", profile).unwrap();
        let text = fs::read_to_string(repo.path()).unwrap();
        for absent in [
            "dynamic_toolsets",
            "timeout",
            "max_response_bytes",
            "log_level",
        ] {
            assert!(!text.contains(absent), "{absent}: {text}");
        }

        assert!(repo.remove("work").unwrap());
        assert!(!repo.remove("work").unwrap());
        assert!(repo.remove("../evil").is_err());
        // Временный файл после записи не остаётся.
        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(files, [std::ffi::OsString::from(PROFILES_FILE)]);
    }
}

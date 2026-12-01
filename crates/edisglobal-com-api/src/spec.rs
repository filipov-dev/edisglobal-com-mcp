//! Снимок спецификации API кабинета EDIS Global.
//!
//! Кабинет описан тремя сущностями, и все они описаны одним снимком:
//! - `session` — сервер аутентификации (`session.edisglobal.com`): единственная
//!   функция auth, выдающая на каждый KVM VPS сессию (`api_host`, `signature`,
//!   `valid_until`);
//! - `kvm` — Management API: питание, ISO, переустановка, трафик-пул, VNC, PTR,
//!   webhooks. Базовый адрес динамический — `api_host` из ответа auth, поэтому в
//!   каталоге `apis.kvm` — плейсхолдер, который клиент подменяет рабочим хостом;
//! - `order` — Order API (`order.edisglobal.com`): каталог тарифов и локаций,
//!   баланс, заказы; email и пароль клиент добавляет сам, в схемах их нет.
//!
//! Функции описаны каталогом `spec/catalog.json` (по каждой — API, метод,
//! путь-шаблон и параметры из публичной документации EDIS), а превращение функций
//! в MCP-инструменты задано дополнением `spec/overlay.json` (наборы, уровни
//! доступа, `confirm`, описания). Типы этого модуля — контракт между снимком,
//! генератором (`build.rs`) и исполнителями запросов. Правила ведения снимка —
//! в `spec/README.md`.
//!
//! Ошибки снимка ловятся сборкой: `build.rs` проверяет, что каждая операция
//! дополнения ссылается на функцию каталога и набор инструментов, поэтому
//! разбор снимка здесь паникует только на JSON, который сборка отследила бы
//! раньше.

use std::collections::BTreeMap;

use serde::Deserialize;

/// Уровень доступа операции.
///
/// Уровни упорядочены: `Read < Write < Destructive`; [`AccessLevel::Internal`] —
/// служебная операция (auth), в MCP-инструменты не превращается и в проверке
/// уровней доступа профиля не участвует.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessLevel {
    Read,
    Write,
    Destructive,
    Internal,
}

impl AccessLevel {
    /// Разрешает ли текущий уровень профиля операцию с уровнем `required`.
    pub fn allows(self, required: Self) -> bool {
        required <= self
    }

    /// Строчное имя уровня: `read`, `write`, `destructive` или `internal`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
            Self::Internal => "internal",
        }
    }
}

/// Какая из сущностей кабинета выполняет функцию.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    /// Сервер аутентификации: `session.edisglobal.com`.
    Session,
    /// Management API: питание, ISO, переустановка и прочее управление VPS.
    /// Базовый адрес — динамический `api_host` из ответа auth.
    Kvm,
    /// Order API: каталог, баланс, заказы — `order.edisglobal.com`.
    Order,
    /// Looking Glass API: ping, TCP port, MTR, traceroute с узлов EDIS.
    /// Публичный API без аутентификации; узел задаётся параметром `node`
    /// (например `at.edisglobal.com`), базовый адрес в каталоге — плейсхолдер.
    #[serde(rename = "looking-glass")]
    LookingGlass,
}

impl Api {
    /// Ключ базового адреса в каталоге (`apis`).
    pub fn base_key(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Kvm => "kvm",
            Self::Order => "order",
            Self::LookingGlass => "looking-glass",
        }
    }
}

/// Где передаётся параметр функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamLocation {
    /// Строка запроса (после `?` в URL).
    Query,
    /// Тело POST-формы (`application/x-www-form-urlencoded`); пароль уходит
    /// только в форме auth, не в query.
    Form,
    /// Подстановка в путь-шаблон функции (`{...}`).
    Path,
    /// JSON-тело запроса (функции order API с `json: true`).
    Body,
}

/// Параметр функции из каталога.
#[derive(Debug, Clone, Deserialize)]
pub struct ParamDef {
    /// Имя параметра в запросе.
    pub name: String,
    pub location: ParamLocation,
    pub required: bool,
    pub description: String,
}

/// Функция кабинета из каталога снимка.
#[derive(Debug, Clone, Deserialize)]
pub struct FuncDef {
    /// Какая сущность выполняет функцию.
    pub api: Api,
    /// Имя функции: синтетическое имя инструмента (`kvm.power-state`,
    /// `order.services`, ...); auth — единственная именованная по эндпоинту.
    pub name: String,
    /// HTTP-метод: на снимке EDIS все функции — POST.
    pub method: String,
    /// Путь запроса на базовом адресе сущности.
    pub path: String,
    pub params: Vec<ParamDef>,
    /// Тело уходит JSON-объектом, а не формой (`get/services`, `add/upgrade`,
    /// `lg.probes`).
    #[serde(default)]
    pub json: bool,
    /// Тело уходит multipart/form-data (`upload_qcow2`, `standard_ip_change`):
    /// то же, что form-параметры, но multipart-кодированием.
    #[serde(default)]
    pub multipart: bool,
    pub description: String,
}

impl FuncDef {
    /// Параметр по имени.
    pub fn param(&self, name: &str) -> Option<&ParamDef> {
        self.params.iter().find(|param| param.name == name)
    }
}

/// Набор инструментов из файла-дополнения.
#[derive(Debug, Clone, Deserialize)]
pub struct ToolsetDef {
    /// Короткое имя набора для выбора включённых наборов.
    pub slug: String,
    /// Описание набора (на английском, как тексты для агента).
    pub description: String,
}

/// Операция файла-дополнения: функция кабинета, превращаемая в MCP-инструмент.
#[derive(Debug, Clone, Deserialize)]
pub struct OperationSpec {
    /// Имя функции каталога.
    pub func: String,
    /// Набор инструментов; у внутренних операций (`access = internal`) набора нет.
    pub toolset: Option<String>,
    pub access: AccessLevel,
    /// Разрушающая операция: инструмент требует обязательный логический
    /// аргумент `confirm: true` и без него ничего не выполняет.
    #[serde(default)]
    pub confirm: bool,
    /// Описание MCP-инструмента (на английском).
    pub summary: String,
}

/// Каталог функций кабинета (`spec/catalog.json`).
#[derive(Debug, Clone, Deserialize)]
pub struct Catalog {
    /// Базовые адреса сущностей по ключу [`Api::base_key`]. `apis.kvm` —
    /// плейсхолдер: рабочий хост kvm клиент берёт из ответа auth.
    pub apis: BTreeMap<String, String>,
    pub funcs: Vec<FuncDef>,
}

impl Catalog {
    /// Базовый адрес сущности. Паника допустима: сборка проверяет, что каждая
    /// функция ссылается на описанный в каталоге API.
    pub fn base_of(&self, api: Api) -> &str {
        self.apis
            .get(api.base_key())
            .expect("apis: базовый адрес API из снимка")
    }
}

/// Файл-дополнение (`spec/overlay.json`): наборы инструментов и операции.
#[derive(Debug, Clone, Deserialize)]
pub struct Overlay {
    pub toolsets: Vec<ToolsetDef>,
    pub operations: Vec<OperationSpec>,
}

const CATALOG_SNAPSHOT: &str = include_str!("../spec/catalog.json");
const OVERLAY_SNAPSHOT: &str = include_str!("../spec/overlay.json");

/// Разбор каталога из текста снимка. Паника допустима: корректность снимка
/// проверяет сборка, до запуска сервера некорректный код не доходит.
pub(crate) fn parse_catalog(raw: &str) -> Catalog {
    serde_json::from_str(raw).expect("spec/catalog.json: некорректный снимок спецификации")
}

/// Разбор файла-дополнения из текста снимка; см. [`parse_catalog`].
pub(crate) fn parse_overlay(raw: &str) -> Overlay {
    serde_json::from_str(raw).expect("spec/overlay.json: некорректный снимок спецификации")
}

/// Каталог функций из снимка спецификации.
pub fn load_catalog() -> Catalog {
    parse_catalog(CATALOG_SNAPSHOT)
}

/// Файл-дополнение из снимка спецификации.
pub fn load_overlay() -> Overlay {
    parse_overlay(OVERLAY_SNAPSHOT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_levels_are_ordered() {
        assert!(AccessLevel::Destructive.allows(AccessLevel::Write));
        assert!(AccessLevel::Write.allows(AccessLevel::Read));
        assert!(!AccessLevel::Read.allows(AccessLevel::Write));
        assert!(!AccessLevel::Write.allows(AccessLevel::Destructive));
        // Внутренние операции ни один уровень доступа профиля не разрешает.
        assert!(!AccessLevel::Destructive.allows(AccessLevel::Internal));
    }

    #[test]
    fn access_level_names() {
        assert_eq!(AccessLevel::Read.as_str(), "read");
        assert_eq!(AccessLevel::Write.as_str(), "write");
        assert_eq!(AccessLevel::Destructive.as_str(), "destructive");
        assert_eq!(AccessLevel::Internal.as_str(), "internal");
    }

    #[test]
    fn snapshot_loads() {
        let catalog = load_catalog();
        assert_eq!(
            catalog.base_of(Api::Session),
            "https://session.edisglobal.com"
        );
        assert_eq!(catalog.base_of(Api::Order), "https://order.edisglobal.com");

        // auth — единственная функция сущности session, параметры — форма.
        let auth = catalog
            .funcs
            .iter()
            .find(|func| func.name == "auth")
            .expect("функция auth в снимке");
        assert_eq!(auth.api, Api::Session);
        assert_eq!(auth.path, "/kvm/v2/get/auth");
        assert_eq!(
            auth.param("pw").map(|param| param.location),
            Some(ParamLocation::Form)
        );

        // kvm-функции несут kvm_id, json-функции order помечены.
        let power = catalog
            .funcs
            .iter()
            .find(|func| func.name == "kvm.power-state")
            .expect("kvm.power-state в снимке");
        assert_eq!(power.api, Api::Kvm);
        assert_eq!(power.path, "/kvm/v2/get/power");
        assert!(
            power.param("kvm_id").is_some_and(|param| param.required),
            "у kvm-функции должен быть kvm_id"
        );
        let services = catalog
            .funcs
            .iter()
            .find(|func| func.name == "order.services")
            .expect("order.services в снимке");
        assert_eq!(services.api, Api::Order);
        assert!(services.json, "order.services уходит JSON-телом");

        let overlay = load_overlay();
        assert!(
            overlay
                .toolsets
                .iter()
                .any(|toolset| toolset.slug == "power")
        );
        // Переустановка — destructive с подтверждением.
        let reinstall = overlay
            .operations
            .iter()
            .find(|op| op.func == "kvm.reinstall")
            .expect("kvm.reinstall в дополнении");
        assert_eq!(reinstall.access, AccessLevel::Destructive);
        assert!(reinstall.confirm);
    }
}

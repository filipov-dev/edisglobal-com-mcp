//! Снимок спецификации API кабинета EDIS Global.
//!
//! Кабинет описан четырьмя сущностями, и все они описаны одним снимком:
//! - `session` — сервер аутентификации (`session.edisglobal.com`): единственная
//!   функция auth, выдающая на каждый KVM VPS сессию (`api_host`, `signature`,
//!   `valid_until`); в инструменты не превращается ([`AUTH_PATH`] — для клиента);
//! - `kvm` — Management API: питание, ISO, переустановка, трафик-пул, VNC, PTR,
//!   webhooks. Базовый адрес динамический — `api_host` из ответа auth;
//! - `order` — Order API (`order.edisglobal.com`): каталог тарифов и локаций,
//!   баланс, заказы; email и пароль клиент добавляет сам, в схемах их нет;
//! - `looking-glass` — публичный Looking Glass с узлов EDIS, без аутентификации.
//!
//! Функции описаны каталогом `spec/catalog.json`, превращение функций в MCP-инструменты
//! задано дополнением `spec/overlay.json` (наборы, уровни доступа, `confirm`, описания).
//! `build.rs` проверяет снимок и генерирует из него статические таблицы этого модуля
//! ([`operations`], [`toolsets`]) — контракт между снимком, ядром инструментов и
//! клиентом. Правила ведения снимка — в `spec/README.md`.

/// Уровень доступа операции. Уровни упорядочены: `Read < Write < Destructive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccessLevel {
    Read,
    Write,
    Destructive,
}

impl AccessLevel {
    /// Разрешает ли текущий уровень профиля операцию с уровнем `required`.
    pub fn allows(self, required: Self) -> bool {
        required <= self
    }

    /// Строчное имя уровня: `read`, `write` или `destructive`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
        }
    }
}

/// Какая из сущностей кабинета выполняет функцию.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Api {
    /// Сервер аутентификации: `session.edisglobal.com`.
    Session,
    /// Management API: управление VPS. Базовый адрес — `api_host` из ответа auth.
    Kvm,
    /// Order API: каталог, баланс, заказы — `order.edisglobal.com`.
    Order,
    /// Looking Glass API: ping, TCP port, MTR, traceroute с узлов EDIS. Публичный API без
    /// аутентификации; узел задаётся параметром `node`.
    LookingGlass,
}

impl Api {
    /// Имя сущности в аргументах `api_request` и ответах `api_search`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Kvm => "kvm",
            Self::Order => "order",
            Self::LookingGlass => "looking-glass",
        }
    }

    /// Сущность по имени ([`Api::as_str`]); `session` извне не вызывается.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "kvm" => Some(Self::Kvm),
            "order" => Some(Self::Order),
            "looking-glass" => Some(Self::LookingGlass),
            _ => None,
        }
    }
}

/// HTTP-метод функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Delete,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Delete => "DELETE",
        }
    }
}

/// Где передаётся параметр функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamLocation {
    /// Строка запроса (после `?` в URL).
    Query,
    /// Тело POST-формы (`application/x-www-form-urlencoded` или multipart).
    Form,
    /// Подстановка в путь-шаблон функции (`{...}`).
    Path,
    /// JSON-тело запроса (функции с `json: true`).
    Body,
}

/// Вид значения параметра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    /// Строка (числа и JSON агент тоже передаёт строкой или значением).
    String,
    /// Путь к локальному файлу: файл читает сервер, путь проверяет политика файлов.
    File,
}

/// Параметр функции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamDef {
    pub name: &'static str,
    pub location: ParamLocation,
    pub required: bool,
    pub kind: ParamKind,
    pub description: &'static str,
}

/// Набор инструментов из файла-дополнения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolsetDef {
    /// Короткое имя набора.
    pub slug: &'static str,
    /// Описание набора (на английском, как тексты для агента).
    pub description: &'static str,
}

/// Операция снимка: функция кабинета, которая становится MCP-инструментом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationDef {
    /// Имя инструмента: `kvm_power_state`.
    pub tool_name: &'static str,
    /// Имя функции в снимке: `kvm.power-state`.
    pub func: &'static str,
    /// Имя инструмента до версии 0.2.0: `kvm-power-state`.
    pub legacy_name: &'static str,
    pub api: Api,
    pub method: HttpMethod,
    /// Путь запроса на базовом адресе сущности.
    pub path: &'static str,
    pub params: &'static [ParamDef],
    /// Тело уходит JSON-объектом, а не формой.
    pub json: bool,
    /// Тело уходит multipart/form-data (загрузка qcow2, смена IP).
    pub multipart: bool,
    pub access: AccessLevel,
    pub toolset: &'static str,
    /// Опасная операция: инструмент требует `confirm: true` и без него ничего не отправляет.
    pub confirm: bool,
    /// Короткое описание для агента (на английском).
    pub summary: &'static str,
    /// Подробности из документации EDIS (на английском).
    pub description: &'static str,
    /// JSON-схема аргументов инструмента (без `jq`, его добавляет ядро).
    pub input_schema: &'static str,
}

impl OperationDef {
    /// Параметр по имени.
    pub fn param(&self, name: &str) -> Option<&'static ParamDef> {
        self.params.iter().find(|param| param.name == name)
    }
}

mod generated {
    use super::*;

    include!(concat!(env!("OUT_DIR"), "/operations.rs"));
}

pub use generated::AUTH_PATH;

/// Операции снимка в порядке файла-дополнения (без внутренней `auth`).
pub fn operations() -> &'static [OperationDef] {
    generated::OPERATIONS
}

/// Наборы инструментов в порядке файла-дополнения.
pub fn toolsets() -> &'static [ToolsetDef] {
    generated::TOOLSETS
}

/// Операция по имени инструмента.
pub fn find(tool_name: &str) -> Option<&'static OperationDef> {
    operations().iter().find(|op| op.tool_name == tool_name)
}

/// Операция по прежнему имени инструмента (`kvm-power-state`) или имени функции
/// (`kvm.power-state`).
pub fn find_legacy(name: &str) -> Option<&'static OperationDef> {
    operations()
        .iter()
        .find(|op| op.legacy_name == name || op.func == name)
}

/// Набор по slug.
pub fn find_toolset(slug: &str) -> Option<&'static ToolsetDef> {
    toolsets().iter().find(|toolset| toolset.slug == slug)
}

/// Операция сущности `api` с путём `path` (для уровня доступа `api_request`).
pub fn find_route(api: Api, path: &str) -> Option<&'static OperationDef> {
    operations()
        .iter()
        .find(|op| op.api == api && op.path == path)
}

/// Базовый адрес сущности из снимка. У `kvm` это плейсхолдер (рабочий хост — из сессии), у
/// `looking-glass` — узел по умолчанию.
pub fn base_url(api: Api) -> &'static str {
    generated::BASES
        .iter()
        .find(|(known, _)| *known == api)
        .map(|(_, base)| *base)
        .unwrap_or_default()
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
        assert_eq!(AccessLevel::Destructive.as_str(), "destructive");
    }

    #[test]
    fn snapshot_tables() {
        assert_eq!(base_url(Api::Session), "https://session.edisglobal.com");
        assert_eq!(base_url(Api::Order), "https://order.edisglobal.com");
        assert_eq!(AUTH_PATH, "/kvm/v2/get/auth");

        let power = find("kvm_power_state").unwrap();
        assert_eq!(power.api, Api::Kvm);
        assert_eq!(power.path, "/kvm/v2/get/power");
        assert_eq!(power.legacy_name, "kvm-power-state");
        assert!(power.param("kvm_id").is_some_and(|param| param.required));
        assert_eq!(find_legacy("kvm-power-state"), Some(power));
        assert_eq!(find_legacy("kvm.power-state"), Some(power));
        assert_eq!(find_route(Api::Kvm, "/kvm/v2/get/power"), Some(power));
        assert!(find_route(Api::Order, "/kvm/v2/get/power").is_none());

        let services = find("order_services").unwrap();
        assert!(services.json);
        let reinstall = find("kvm_reinstall").unwrap();
        assert_eq!(reinstall.access, AccessLevel::Destructive);
        assert!(reinstall.confirm);
        let disk = find("kvm_replace_disk").unwrap();
        assert!(disk.multipart);
        assert_eq!(
            disk.param("file").map(|param| param.kind),
            Some(ParamKind::File)
        );
        assert!(find_toolset("power").is_some());
        assert!(
            operations()
                .iter()
                .all(|op| find_toolset(op.toolset).is_some())
        );
    }

    #[test]
    fn schemas_are_json_objects() {
        for op in operations() {
            let schema: serde_json::Value = serde_json::from_str(op.input_schema).unwrap();
            assert_eq!(schema["type"], "object", "{}", op.tool_name);
            let required = schema["required"].as_array().unwrap();
            assert_eq!(
                required.iter().any(|name| name == "confirm"),
                op.confirm,
                "{}",
                op.tool_name
            );
            assert!(
                op.tool_name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{}",
                op.tool_name
            );
        }
    }
}

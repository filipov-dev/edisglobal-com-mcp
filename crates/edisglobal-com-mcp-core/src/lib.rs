//! Ядро MCP-сервера кабинета EDIS Global: регистрация инструментов, уровни доступа и
//! инструкции для агентов. Не зависит от транспорта: бинарник `edisglobal-com-mcp`
//! подключает stdio.
//!
//! - [`server`] — обработчик `rmcp` ([`EdisServer`]) и инструкции для агента;
//! - [`registry`] — какие инструменты регистрируются при заданных [`ServerOptions`];
//! - [`request`] — сборка вызова кабинета из аргументов инструмента и его отправка;
//! - [`api_request`] — инструмент запроса к произвольному пути API;
//! - [`api_search`] — поиск по всем операциям, в том числе выключенным;
//! - [`error`] — ошибки вызова с текстом для агента;
//! - [`redact`] — вырезание значений, похожих на учётные данные, из ответов;
//! - [`files`] — политика доступа к локальным файлам;
//! - [`jq`] — фильтр ответа в стиле jq (аргумент `jq`);
//! - [`toolsets`] — наборы инструментов и набор по умолчанию;
//! - [`dynamic_toolsets`] — `list_toolsets`, `enable_toolset`, `disable_toolset`
//!   (наборы по запросу).

pub mod api_request;
pub mod api_search;
pub mod dynamic_toolsets;
pub mod error;
pub mod files;
pub mod jq;
pub mod redact;
pub mod registry;
pub mod request;
pub mod server;
pub mod toolsets;

pub use edisglobal_com_api;
pub use error::ToolError;
pub use files::{FilePolicy, FilePolicyError};
pub use jq::JqRunner;
pub use registry::{RegisteredTool, ToolKind, ToolRegistry, access_name};
pub use server::{EdisServer, SERVER_NAME};
pub use toolsets::{
    ALL_TOOLSETS, Toolset, available_toolsets, effective_toolsets, normalize_toolsets,
};

use edisglobal_com_api::AccessLevel;

/// Настройки MCP-сервера.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// Максимальный разрешённый уровень доступа. Инструменты выше него не регистрируются.
    pub max_access: AccessLevel,
    /// Включённые наборы инструментов (slug или `all`). `None` или пустой список — набор
    /// по умолчанию (все наборы). При `dynamic_toolsets` — наборы, включённые при запуске
    /// (`None` — ни одного).
    pub toolsets: Option<Vec<String>>,
    /// Динамические наборы: при запуске регистрируются только `api_search`, `api_request`
    /// и инструменты управления наборами, остальные агент включает `enable_toolset`
    /// (см. [`dynamic_toolsets`]). Уровень доступа действует как обычно.
    pub dynamic_toolsets: bool,
    /// Как выполняются фильтры `jq` (см. [`jq`]). По умолчанию — в потоке этого процесса;
    /// `serve` выполняет их в отдельном процессе.
    pub jq: JqRunner,
    /// Профиль, с которым запущен сервер; подставляется в подсказки инструкций
    /// (`edisglobal-com-mcp auth login --profile …`).
    pub profile: Option<String>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            max_access: AccessLevel::Read,
            toolsets: None,
            dynamic_toolsets: false,
            jq: JqRunner::default(),
            profile: None,
        }
    }
}

//! Реестр MCP-инструментов сервера.
//!
//! Строится при запуске из `edisglobal_com_api::spec::operations()` с учётом
//! [`ServerOptions`]: инструменты выше `max_access` и вне включённых наборов не регистрируются,
//! поэтому не видны в `tools/list` и не вызываются. Для незарегистрированных, но известных
//! инструментов [`ToolRegistry::unavailable_reason`] объясняет, что их включает; для имён
//! инструментов до версии 0.2.0 (`kvm-power-state`) — как инструмент называется теперь.
//!
//! Схема аргументов инструмента — `input_schema` операции и два добавления: необязательный
//! фильтр ответа `jq` ([`crate::jq`]) и необязательный `save_to` (сохранить ответ в файл,
//! [`crate::request::SAVE_TO_ARG`]).
//!
//! Кроме операций, всегда (независимо от наборов) регистрируются `api_search` (поиск по
//! всем операциям, только чтение) и `api_request` (запрос к любому пути API в пределах уровня
//! доступа сервера; аннотации — по максимальному уровню).
//!
//! В режиме динамических наборов ([`ServerOptions::dynamic_toolsets`]) реестр — снимок для
//! текущего списка включённых наборов: сервер пересобирает его через
//! [`ToolRegistry::with_toolsets`] при `enable_toolset`/`disable_toolset`. Пустой список
//! в этом режиме означает «ни одного набора», а не набор по умолчанию.

use std::collections::HashMap;
use std::sync::Arc;

use edisglobal_com_api::spec::{
    AccessLevel, Api, OperationDef, ParamKind, find, find_legacy, operations,
};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::Value;

use crate::ServerOptions;
use crate::api_request::{API_REQUEST_TOOL, api_request_tool};
use crate::api_search::{API_SEARCH_TOOL, api_search_tool};
use crate::dynamic_toolsets::{
    ENABLE_TOOLSET_TOOL, disable_toolset_tool, enable_toolset_tool, list_toolsets_tool,
};
use crate::jq::{JQ_ARG, add_jq_argument};
use crate::request::{SAVE_TO_ARG, add_save_to_argument};
use crate::toolsets::{effective_toolsets, normalize_toolsets};

/// Где пользователь меняет настройки сервера; фраза продолжает «allow …».
pub const SETTINGS_PLACE: &str = "for the server's profile (`edisglobal-com-mcp ui`)";

/// Что выполняет инструмент.
#[derive(Debug, Clone, Copy)]
pub enum ToolKind {
    /// Сгенерированная операция кабинета.
    Operation(&'static OperationDef),
    /// `api_request`: запрос к произвольному пути API.
    ApiRequest,
    /// `api_search`: поиск по таблице операций, без обращения к API.
    ApiSearch,
    /// `list_toolsets`: наборы инструментов и какие из них включены (динамический режим).
    ListToolsets,
    /// `enable_toolset`: включить набор (динамический режим).
    EnableToolset,
    /// `disable_toolset`: выключить набор (динамический режим).
    DisableToolset,
}

/// Зарегистрированный инструмент: описание для `tools/list` и обработчик.
#[derive(Debug, Clone)]
pub struct RegisteredTool {
    pub tool: Tool,
    pub kind: ToolKind,
    /// Уровень доступа инструмента; у `api_request` — максимальный уровень сервера.
    pub access: AccessLevel,
}

/// Набор инструментов, доступных при заданных [`ServerOptions`].
#[derive(Debug, Clone)]
pub struct ToolRegistry {
    tools: Vec<RegisteredTool>,
    index: HashMap<String, usize>,
    /// Включённые наборы (slug).
    toolsets: Vec<String>,
    max_access: AccessLevel,
    /// Режим динамических наборов ([`ServerOptions::dynamic_toolsets`]).
    dynamic: bool,
}

impl ToolRegistry {
    /// Строит реестр. Ошибка — неизвестный набор инструментов или некорректная схема
    /// в сгенерированной таблице (последнее — ошибка генератора).
    pub fn new(options: &ServerOptions) -> Result<Self, String> {
        let selected = match &options.toolsets {
            Some(names) => Some(normalize_toolsets(names)?),
            None => None,
        };
        let toolsets = if options.dynamic_toolsets {
            selected.unwrap_or_default()
        } else {
            effective_toolsets(selected.as_deref())
        };
        Self {
            tools: Vec::new(),
            index: HashMap::new(),
            toolsets,
            max_access: options.max_access,
            dynamic: options.dynamic_toolsets,
        }
        .populate()
    }

    /// Тот же реестр с другим списком включённых наборов (динамический режим).
    /// Ошибка — неизвестный набор.
    pub fn with_toolsets(&self, toolsets: &[String]) -> Result<Self, String> {
        let toolsets = normalize_toolsets(toolsets)?;
        Self {
            tools: Vec::new(),
            index: HashMap::new(),
            toolsets: if self.dynamic {
                toolsets
            } else {
                effective_toolsets(Some(&toolsets))
            },
            max_access: self.max_access,
            dynamic: self.dynamic,
        }
        .populate()
    }

    /// Заполняет пустой реестр инструментами по его настройкам.
    fn populate(self) -> Result<Self, String> {
        let mut registry = self;
        let max_access = registry.max_access;
        for op in operations() {
            if registry.operation_enabled(op) {
                let tool = operation_tool(op)?;
                registry.push(RegisteredTool {
                    tool,
                    kind: ToolKind::Operation(op),
                    access: op.access,
                });
            }
        }
        for name in [API_REQUEST_TOOL, API_SEARCH_TOOL] {
            if find(name).is_some() {
                return Err(format!(
                    "operation `{name}` clashes with the built-in tool of the same name"
                ));
            }
        }
        registry.push(RegisteredTool {
            tool: api_request_tool(max_access),
            kind: ToolKind::ApiRequest,
            access: max_access,
        });
        registry.push(RegisteredTool {
            tool: api_search_tool(),
            kind: ToolKind::ApiSearch,
            access: AccessLevel::Read,
        });
        if registry.dynamic {
            // Управление наборами меняет только список инструментов этого сервера,
            // кабинета не касается — уровень чтения.
            for (tool, kind) in [
                (list_toolsets_tool(), ToolKind::ListToolsets),
                (enable_toolset_tool(), ToolKind::EnableToolset),
                (disable_toolset_tool(), ToolKind::DisableToolset),
            ] {
                registry.push(RegisteredTool {
                    tool,
                    kind,
                    access: AccessLevel::Read,
                });
            }
        }
        Ok(registry)
    }

    fn operation_enabled(&self, op: &OperationDef) -> bool {
        self.max_access.allows(op.access) && self.toolset_enabled(op.toolset)
    }

    /// Включён ли набор `slug`.
    pub fn toolset_enabled(&self, slug: &str) -> bool {
        self.toolsets.iter().any(|name| name == slug)
    }

    /// Включённые наборы (slug).
    pub fn enabled_toolsets(&self) -> &[String] {
        &self.toolsets
    }

    /// Максимальный уровень доступа сервера.
    pub fn max_access(&self) -> AccessLevel {
        self.max_access
    }

    /// Режим динамических наборов: наборы включаются инструментом `enable_toolset`.
    pub fn is_dynamic(&self) -> bool {
        self.dynamic
    }

    fn push(&mut self, tool: RegisteredTool) {
        self.index
            .insert(tool.tool.name.to_string(), self.tools.len());
        self.tools.push(tool);
    }

    /// Зарегистрированные инструменты в порядке регистрации: операции в порядке снимка,
    /// затем `api_request`, `api_search` и инструменты динамических наборов.
    pub fn iter(&self) -> impl Iterator<Item = &RegisteredTool> {
        self.tools.iter()
    }

    /// Описания инструментов для `tools/list`.
    pub fn tools(&self) -> Vec<Tool> {
        self.tools.iter().map(|t| t.tool.clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&RegisteredTool> {
        self.index.get(name).and_then(|&i| self.tools.get(i))
    }

    /// Почему известный инструмент не зарегистрирован; `None` — инструмент неизвестен или
    /// зарегистрирован. Прежнее имя инструмента (`kvm-power-state`) объясняется новым.
    pub fn unavailable_reason(&self, name: &str) -> Option<String> {
        if self.get(name).is_some() {
            return None;
        }
        if find(name).is_none()
            && let Some(op) = find_legacy(name)
        {
            let mut text = format!(
                "tool `{name}` was renamed to `{}` in edisglobal-com-mcp 0.2.0 (tool names use \
                 `_` now); call `{}` with the same arguments",
                op.tool_name, op.tool_name
            );
            if let Some(reason) = self.unavailable_reason(op.tool_name) {
                text.push_str(". Note: ");
                text.push_str(&reason);
            }
            return Some(text);
        }
        let op = find(name)?;
        if !self.max_access.allows(op.access) {
            return Some(format!(
                "tool `{name}` is disabled: it {} and the server runs with {} access. Ask the \
                 user to {} if this is intended",
                access_verb(op.access),
                access_name(self.max_access),
                access_hint(op.access),
            ));
        }
        if !self.toolset_enabled(op.toolset) {
            if self.dynamic {
                return Some(format!(
                    "tool `{name}` belongs to toolset `{slug}`, which is not enabled: call \
                     `{ENABLE_TOOLSET_TOOL}` with `toolset: \"{slug}\"` first, or call the same \
                     operation with `api_request` (api `{api}`, path `{path}`)",
                    slug = op.toolset,
                    api = op.api.as_str(),
                    path = op.path,
                ));
            }
            return Some(format!(
                "tool `{name}` belongs to toolset `{}`, which is not enabled (enabled: {}): call \
                 the same operation with `api_request` (api `{}`, path `{}`), or ask the user to \
                 enable the toolset {}",
                op.toolset,
                self.toolsets.join(", "),
                op.api.as_str(),
                op.path,
                settings_change(),
            ));
        }
        None
    }
}

/// Описание MCP-инструмента для операции.
///
/// Схема — `input_schema` операции плюс `jq` и `save_to`, описание — `summary`,
/// `description`, подсказки по сущности кабинета и уровень доступа.
pub fn operation_tool(op: &'static OperationDef) -> Result<Tool, String> {
    let mut schema: JsonObject = serde_json::from_str(op.input_schema)
        .map_err(|err| format!("{}: invalid input schema: {err}", op.tool_name))?;
    for reserved in [JQ_ARG, SAVE_TO_ARG] {
        if schema
            .get("properties")
            .and_then(|properties| properties.get(reserved))
            .is_some()
        {
            return Err(format!(
                "{}: parameter `{reserved}` clashes with the built-in argument",
                op.tool_name
            ));
        }
    }
    add_jq_argument(&mut schema);
    add_save_to_argument(&mut schema);

    let summary = op.summary.trim();
    let mut description = summary.to_owned();
    let details = op.description.trim();
    if !details.is_empty() && details != summary {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str(details);
    }
    match op.api {
        Api::Kvm => description.push_str(
            "\n\nPass `kvm_id` (from `order_services`); the VPS session is opened automatically.",
        ),
        Api::LookingGlass => description.push_str(
            "\n\nPass `node` (a Looking Glass node hostname from `lg_locations`); public API, \
             no authentication.",
        ),
        Api::Order => description
            .push_str("\n\nCredentials are added by the server; never pass them in arguments."),
        Api::Session => {}
    }
    if op.params.iter().any(|p| p.kind == ParamKind::File) {
        description.push_str(
            "\n\nFile arguments take a path to a local file inside the directories allowed by \
             the server (see the server instructions).",
        );
    }
    description.push_str("\n\nAccess: ");
    description.push_str(match op.access {
        AccessLevel::Read => "read-only.",
        AccessLevel::Write => "write (creates or changes data).",
        AccessLevel::Destructive => "destructive (irreversible changes, real orders or data loss).",
    });
    if op.confirm {
        description.push_str(
            " Requires `confirm: true`: ask the user first; without it nothing is executed.",
        );
    }

    let mut tool = Tool::new(op.tool_name, description, Arc::new(schema));
    if !summary.is_empty() {
        tool.title = Some(summary.to_owned());
    }
    tool.annotations = Some(annotations(op));
    Ok(tool)
}

/// Аннотации по уровню доступа. Все функции кабинета, кроме Looking Glass, — POST, поэтому
/// идемпотентность не объявляется.
fn annotations(op: &OperationDef) -> ToolAnnotations {
    let summary = op.summary.trim();
    let base = if summary.is_empty() {
        ToolAnnotations::new()
    } else {
        ToolAnnotations::with_title(summary)
    }
    .open_world(true);
    match op.access {
        AccessLevel::Read => base.read_only(true),
        AccessLevel::Write => base.read_only(false).destructive(false),
        AccessLevel::Destructive => base.read_only(false).destructive(true),
    }
}

pub(crate) fn access_verb(access: AccessLevel) -> &'static str {
    match access {
        AccessLevel::Read => "reads data",
        AccessLevel::Write => "creates or changes data",
        AccessLevel::Destructive => "makes irreversible changes (data loss or real orders)",
    }
}

/// Название уровня доступа для сообщений и инструкций.
pub fn access_name(access: AccessLevel) -> &'static str {
    match access {
        AccessLevel::Read => "read-only",
        AccessLevel::Write => "write",
        AccessLevel::Destructive => "destructive",
    }
}

/// Где пользователь меняет настройку и что перезапускает; фраза продолжает «allow …».
pub fn settings_change() -> String {
    format!("{SETTINGS_PLACE} and restart the MCP client")
}

/// Что пользователь делает, чтобы включить уровень `access`; фраза продолжает «Ask the user
/// to …».
pub fn access_hint(access: AccessLevel) -> String {
    match access {
        AccessLevel::Read => "keep the read-only access".to_owned(),
        level => format!(
            "allow `{}` access {}",
            access_name(level),
            settings_change()
        ),
    }
}

/// Объект JSON из значения (пустой, если это не объект).
pub(crate) fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

#[cfg(test)]
mod tests {
    use edisglobal_com_api::spec::toolsets;
    use serde_json::json;

    use super::*;

    fn options(max_access: AccessLevel, toolsets: Option<&[&str]>) -> ServerOptions {
        ServerOptions {
            max_access,
            toolsets: toolsets.map(|t| t.iter().map(|s| s.to_string()).collect()),
            ..ServerOptions::default()
        }
    }

    fn names(registry: &ToolRegistry) -> Vec<String> {
        registry.iter().map(|t| t.tool.name.to_string()).collect()
    }

    #[test]
    fn read_level_registers_only_read_tools() {
        let registry = ToolRegistry::new(&options(AccessLevel::Read, None)).unwrap();
        let tools = names(&registry);
        for name in [
            "order_services",
            "order_balance",
            "kvm_power_state",
            "ptr_get",
            "lg_ping",
            "lg_locations",
            "api_request",
            "api_search",
        ] {
            assert!(tools.contains(&name.to_owned()), "{name}: {tools:?}");
        }
        for name in ["kvm_power_on", "kvm_reinstall", "order_create", "auth"] {
            assert!(!tools.contains(&name.to_owned()), "{name}: {tools:?}");
        }
        assert_eq!(registry.enabled_toolsets().len(), toolsets().len());
        let expected = operations()
            .iter()
            .filter(|op| op.access == AccessLevel::Read)
            .count()
            + 2;
        assert_eq!(registry.len(), expected);
        let api_request = registry.get("api_request").unwrap();
        assert_eq!(api_request.access, AccessLevel::Read);
    }

    #[test]
    fn levels_and_toolsets_limit_tools() {
        let write = ToolRegistry::new(&options(AccessLevel::Write, None)).unwrap();
        assert!(write.get("kvm_power_on").is_some());
        assert!(write.get("ptr_set").is_some());
        assert!(write.get("kvm_reinstall").is_none());
        let all = ToolRegistry::new(&options(AccessLevel::Destructive, Some(&["all"]))).unwrap();
        assert_eq!(all.len(), operations().len() + 2);
        let dns = ToolRegistry::new(&options(AccessLevel::Destructive, Some(&["dns"]))).unwrap();
        assert_eq!(dns.len(), 3 + 2);
        assert!(ToolRegistry::new(&options(AccessLevel::Read, Some(&["nope"]))).is_err());
    }

    #[test]
    fn schemas_carry_jq_save_to_and_confirm() {
        let registry = ToolRegistry::new(&options(AccessLevel::Destructive, None)).unwrap();
        let tool = &registry.get("kvm_reinstall").unwrap().tool;
        let properties = tool.input_schema["properties"].as_object().unwrap();
        assert!(properties.contains_key("jq"));
        assert!(properties.contains_key("save_to"));
        assert!(properties.contains_key("confirm"));
        assert!(
            tool.input_schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("confirm"))
        );
        let description = tool.description.as_deref().unwrap();
        assert!(description.contains("destructive"), "{description}");
        assert!(description.contains("`confirm: true`"), "{description}");
        let annotations = tool.annotations.as_ref().unwrap();
        assert_eq!(annotations.destructive_hint, Some(true));
        let read = &registry.get("kvm_power_state").unwrap().tool;
        assert_eq!(
            read.annotations.as_ref().unwrap().read_only_hint,
            Some(true)
        );
    }

    /// Скриншот может не поместиться в предел ответа: описание советует `save_to`.
    #[test]
    fn screenshot_points_to_save_to() {
        let registry = ToolRegistry::new(&options(AccessLevel::Read, None)).unwrap();
        let tool = &registry.get("kvm_screenshot").unwrap().tool;
        let description = tool.description.as_deref().unwrap();
        assert!(description.contains("save_to"), "{description}");
        let schema = serde_json::Value::Object((*tool.input_schema).clone());
        assert!(schema["properties"]["save_to"].is_object(), "{schema}");
    }

    #[test]
    fn reasons_explain_what_enables_a_tool() {
        let registry = ToolRegistry::new(&options(AccessLevel::Read, Some(&["power"]))).unwrap();
        let reason = registry.unavailable_reason("kvm_reinstall").unwrap();
        assert!(reason.contains("`destructive` access"), "{reason}");
        assert!(reason.contains("edisglobal-com-mcp ui"), "{reason}");
        let reason = registry.unavailable_reason("order_balance").unwrap();
        assert!(reason.contains("toolset `order`"), "{reason}");
        assert!(reason.contains("api_request"), "{reason}");
        let reason = registry.unavailable_reason("kvm-power-state").unwrap();
        assert!(reason.contains("renamed to `kvm_power_state`"), "{reason}");
        let reason = registry.unavailable_reason("order-balance").unwrap();
        assert!(reason.contains("renamed to `order_balance`"), "{reason}");
        assert!(reason.contains("toolset `order`"), "{reason}");
        assert!(registry.unavailable_reason("kvm_power_state").is_none());
        assert!(registry.unavailable_reason("nope").is_none());
    }
}

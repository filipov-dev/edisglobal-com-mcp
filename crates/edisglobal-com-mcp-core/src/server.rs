//! Обработчик MCP-сервера `rmcp` без привязки к транспорту.
//!
//! Набор инструментов строится из таблицы операций, поэтому `ServerHandler` реализован
//! вручную, без макросов `#[tool]`. Транспорт подключает бинарник:
//! `EdisServer::new(...)?.serve(stdio())`.
//!
//! Состояние сессии — текущий реестр инструментов: в режиме динамических наборов
//! (`ServerOptions::dynamic_toolsets`) `enable_toolset`/`disable_toolset` подменяют его снимок,
//! и клиент получает `notifications/tools/list_changed`: в сессии с `initialize` — сразу после
//! вызова, в протоколе 2026-07-28 — через подписку `subscriptions/listen`. Клоны сервера делят
//! сессию.
//!
//! Ответ проходит один путь ([`execute`]): вырезание учётных данных ([`crate::redact`] и
//! известные секреты клиента) → фильтр `jq` → лимит размера → `save_to` → пометка о
//! вырезанном. У API EDIS нет постраничной выдачи, поэтому обёртки `pagination` нет.

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, RwLock};

use edisglobal_com_api::EdisClient;
use edisglobal_com_api::spec::{AccessLevel, Api, find_route};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
    ServerConfig, SubscriptionFilter, Tool,
};
use rmcp::service::{RequestContext, SubscriptionContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::ServerOptions;
use crate::api_request;
use crate::api_search;
use crate::dynamic_toolsets;
use crate::error::{ToolError, describe_edis_error_for};
use crate::files::FilePolicy;
use crate::jq::{FILTER_INPUT_LIMIT, JqFilter, JqRunner, take_jq};
use crate::redact::{redact_json, redact_message};
use crate::registry::{SETTINGS_PLACE, ToolKind, ToolRegistry, access_name, settings_change};
use crate::request::{Prepared, build_call, send, take_save_to};

/// Имя сервера в `initialize`.
pub const SERVER_NAME: &str = "edisglobal-com-mcp";

/// MCP-сервер кабинета EDIS Global. Дёшево клонируется; клоны делят сессию.
#[derive(Clone)]
pub struct EdisServer {
    inner: Arc<Inner>,
    session: Arc<Session>,
}

impl std::fmt::Debug for EdisServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdisServer")
            .field("profile", &self.inner.client.profile())
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

struct Inner {
    client: EdisClient,
    options: ServerOptions,
    files: FilePolicy,
    instructions: String,
}

/// Изменяемое состояние одной MCP-сессии.
#[derive(Debug)]
struct Session {
    registry: RwLock<Arc<ToolRegistry>>,
    /// Счётчик изменений списка инструментов: по нему подписки `subscriptions/listen` узнают,
    /// что пора отправить `notifications/tools/list_changed`.
    changes: tokio::sync::watch::Sender<u64>,
}

impl Session {
    fn new(registry: Arc<ToolRegistry>) -> Self {
        Self {
            registry: RwLock::new(registry),
            changes: tokio::sync::watch::Sender::new(0),
        }
    }

    fn registry(&self) -> Arc<ToolRegistry> {
        // Отравленная блокировка не мешает: внутри только `Arc`, его замена атомарна.
        self.registry
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn generation(&self) -> u64 {
        *self.changes.borrow()
    }
}

impl EdisServer {
    /// Создаёт сервер. Ошибка — неизвестный набор инструментов в `options.toolsets`.
    pub fn new(
        client: EdisClient,
        options: ServerOptions,
        files: FilePolicy,
    ) -> Result<Self, String> {
        let registry = Arc::new(ToolRegistry::new(&options)?);
        let instructions = server_instructions(&options, &registry, &files);
        Ok(Self {
            session: Arc::new(Session::new(registry)),
            inner: Arc::new(Inner {
                client,
                options,
                files,
                instructions,
            }),
        })
    }

    /// Текущий реестр инструментов сессии (снимок).
    pub fn registry(&self) -> Arc<ToolRegistry> {
        self.session.registry()
    }

    pub fn instructions(&self) -> &str {
        &self.inner.instructions
    }

    pub fn options(&self) -> &ServerOptions {
        &self.inner.options
    }

    /// Вызов инструмента без транспорта. Ошибки возвращаются как `isError: true`;
    /// `Err` — только для неизвестного инструмента (ошибка протокола).
    pub async fn call(&self, name: &str, args: JsonObject) -> Result<CallToolResult, ErrorData> {
        let registry = self.registry();
        let Some(tool) = registry.get(name) else {
            // Известный, но выключенный (или переименованный) инструмент: агенту объясняем,
            // что делать.
            return match registry.unavailable_reason(name) {
                Some(reason) => Ok(failure(&ToolError::new(reason))),
                None => Err(ErrorData::invalid_params(
                    format!("unknown tool `{name}`"),
                    None,
                )),
            };
        };
        let result = match tool.kind {
            ToolKind::ApiSearch => api_search::search(&args, &registry),
            ToolKind::ListToolsets => dynamic_toolsets::list(&args, &registry),
            ToolKind::EnableToolset => self.toggle_toolsets(&args, true),
            ToolKind::DisableToolset => self.toggle_toolsets(&args, false),
            ToolKind::Operation(op) => {
                self.run(args, |args, files| build_call(op, args, files))
                    .await
            }
            ToolKind::ApiRequest => {
                let max = registry.max_access();
                self.run(args, |args, _| api_request::build(args, max))
                    .await
            }
        };
        let client = &self.inner.client;
        // Защита в глубину: известные секреты не попадают в ответ агенту, даже если API их
        // отразил; тексты ошибок проходят ещё и проверку значений по форме.
        Ok(match result {
            Ok(text) => success(client.scrub(text)),
            Err(err) => {
                let err = ToolError::new(redact_message(&client.scrub(err.message().to_owned())));
                tracing::debug!(tool = name, error = %err, "инструмент завершился ошибкой");
                failure(&err)
            }
        })
    }

    /// Вызов API: `jq` и `save_to` проверяются до запроса, затем `build` собирает вызов.
    async fn run(
        &self,
        mut args: JsonObject,
        build: impl FnOnce(&JsonObject, &FilePolicy) -> Result<Prepared, ToolError>,
    ) -> Result<String, ToolError> {
        let jq = take_jq(&mut args)?;
        let save_to = take_save_to(&mut args, &self.inner.files)?;
        let prepared = build(&args, &self.inner.files)?;
        execute(
            &self.inner.client,
            &prepared,
            jq.as_ref(),
            save_to.as_deref(),
            &self.inner.options.jq,
        )
        .await
    }

    /// `enable_toolset`/`disable_toolset`: пересобирает реестр сессии. Замена делается под
    /// блокировкой записи от текущего реестра, чтобы параллельные вызовы не потеряли изменения.
    fn toggle_toolsets(&self, args: &JsonObject, enable: bool) -> Result<String, ToolError> {
        let mut guard = self
            .session
            .registry
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let toggled = dynamic_toolsets::toggle(&guard, args, enable)?;
        if let Some(next) = toggled.registry {
            tracing::info!(
                toolsets = ?next.enabled_toolsets(),
                tools = next.len(),
                "наборы инструментов изменены"
            );
            *guard = Arc::new(next);
            drop(guard);
            self.session
                .changes
                .send_modify(|generation| *generation += 1);
        }
        Ok(toggled.text)
    }
}

/// Результат инструмента.
fn success(text: String) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

/// Результат инструмента с `isError: true`.
fn failure(err: &ToolError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(err.message())])
}

/// Уровень подготовленного вызова — уровень операции снимка с тем же API и путём; путь вне
/// снимка (только у `api_request`) считается разрушительным. От уровня зависит подсказка к
/// ошибке: изменяющий запрос с неизвестным результатом повторять нельзя.
fn prepared_level(prepared: &Prepared) -> AccessLevel {
    let (api, path) = match prepared {
        Prepared::Kvm { path, .. } => (Api::Kvm, path),
        Prepared::Order { path, .. } => (Api::Order, path),
        Prepared::LookingGlass { path, .. } => (Api::LookingGlass, path),
    };
    find_route(api, path).map_or(AccessLevel::Destructive, |op| op.access)
}

/// Выполняет вызов и готовит текст ответа: вырезание учётных данных → фильтр → лимит →
/// сохранение в файл → пометка о вырезанном.
///
/// Фильтр получает уже очищенный ответ, поэтому не может раскрыть вырезанные значения.
/// С фильтром или `save_to` ответ читается до [`FILTER_INPUT_LIMIT`]: агенту возвращается
/// только результат фильтра или путь к файлу, и лимит ответа сервера применяется к нему.
async fn execute(
    client: &EdisClient,
    prepared: &Prepared,
    jq: Option<&JqFilter>,
    save_to: Option<&Path>,
    runner: &JqRunner,
) -> Result<String, ToolError> {
    let max = client.max_response_bytes();
    let wide = jq.is_some() || save_to.is_some();
    let result = if wide {
        send(
            &client.with_response_limit(FILTER_INPUT_LIMIT.max(max)),
            prepared,
        )
        .await
    } else {
        send(client, prepared).await
    };
    let level = prepared_level(prepared);
    let mut value = result.map_err(|err| ToolError::new(describe_edis_error_for(&err, level)))?;
    let redactions = redact_json(&mut value);
    scrub_json(client, &mut value);
    // Ответ уже получен: изменение (если это запись) выполнено, и агент должен это знать,
    // чтобы не повторять запрос из-за ошибки фильтра или файла.
    let after_request = |problem: String| {
        ToolError::new(format!(
            "the EDIS request succeeded, but {problem}. Repeating a request that changes data \
             would apply the change again"
        ))
    };
    let limit = if save_to.is_some() {
        FILTER_INPUT_LIMIT
    } else {
        max
    };
    let text = match jq {
        Some(filter) => {
            let output = runner.run(filter, value, limit).await.map_err(|err| {
                after_request(format!("the `jq` filter failed: {err}. Fix the filter"))
            })?;
            if output.truncated {
                return Err(after_request(format!(
                    "the filtered result is larger than {limit} bytes; select fewer fields or \
                     items with the filter"
                )));
            }
            output.text
        }
        None => {
            let text = value.to_string();
            if text.len() > limit {
                return Err(after_request(format!(
                    "the response is larger than {limit} bytes and was not returned; select \
                     less with the `jq` argument or save it with `save_to`"
                )));
            }
            text
        }
    };
    let mut text = match save_to {
        None => text,
        Some(path) => {
            save(path, text.as_bytes())
                .map_err(|err| after_request(format!("the response could not be saved: {err}")))?;
            json!({"saved_to": path.display().to_string(), "bytes": text.len()}).to_string()
        }
    };
    if let Some(note) = redactions.note() {
        text.push_str("\n\n");
        text.push_str(&note);
    }
    Ok(text)
}

/// Записывает новый файл; существующий не перезаписывается.
fn save(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Заменяет известные секреты клиента во всех строках и ключах JSON до фильтра `jq`:
/// итоговая `scrub` ищет их только в исходном виде, а фильтр мог бы их преобразовать.
fn scrub_json(client: &EdisClient, value: &mut Value) {
    match value {
        Value::String(text) => {
            let scrubbed = client.scrub(std::mem::take(text));
            *text = scrubbed;
        }
        Value::Array(items) => items.iter_mut().for_each(|item| scrub_json(client, item)),
        Value::Object(map) => {
            let entries = std::mem::take(map);
            for (key, mut item) in entries {
                scrub_json(client, &mut item);
                map.insert(client.scrub(key), item);
            }
        }
        _ => {}
    }
}

impl ServerHandler for EdisServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = if self.inner.options.dynamic_toolsets {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build()
        } else {
            ServerCapabilities::builder().enable_tools().build()
        };
        ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION"))
                    .with_title("EDIS Global"),
            )
            .with_instructions(self.inner.instructions.clone())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.registry().tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let before = self.session.generation();
        let result = self.call(&request.name, args).await;
        // В сессии с `initialize` уведомление уходит сразу; в протоколе 2026-07-28 клиент
        // получает его через подписку (`listen`), а незапрошенные уведомления отклоняет.
        if self.session.generation() != before
            && uses_legacy_session(&context)
            && let Err(err) = context.peer.notify_tool_list_changed().await
        {
            tracing::warn!(error = %err, "не удалось отправить tools/list_changed");
        }
        result.map(Into::into)
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        // Подписка нужна только для смены списка инструментов в динамическом режиме.
        self.inner
            .options
            .dynamic_toolsets
            .then(|| requested.supported_by(&self.get_info().capabilities))
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        if context.accepted().tools_list_changed != Some(true) {
            context.cancelled().await;
            return Ok(());
        }
        let mut changes = self.session.changes.subscribe();
        changes.mark_unchanged();
        loop {
            tokio::select! {
                () = context.cancelled() => return Ok(()),
                changed = changes.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    changes.mark_unchanged();
                    if let Err(err) = context.sink().notify_tool_list_changed().await {
                        tracing::debug!(error = %err, "подписка на tools/list_changed закрыта");
                        return Ok(());
                    }
                }
            }
        }
    }

    fn get_tool(&self, _name: &str) -> Option<Tool> {
        // Аргументы проверяет `build_call` с понятными агенту сообщениями;
        // проверку схемы на стороне rmcp не включаем.
        None
    }
}

/// Сессия с `initialize` (протокол до 2026-07-28): уведомления отправляются без подписки.
fn uses_legacy_session(context: &RequestContext<RoleServer>) -> bool {
    // Версии `YYYY-MM-DD` сравниваются лексикографически так же, как по времени.
    context
        .protocol_version()
        .is_none_or(|version| version.as_str() < ProtocolVersion::V_2026_07_28.as_str())
}

/// Инструкции сервера для агента (поле `instructions` в `initialize`).
pub fn server_instructions(
    options: &ServerOptions,
    registry: &ToolRegistry,
    files: &FilePolicy,
) -> String {
    let change = settings_change();
    let access = match options.max_access {
        AccessLevel::Read => format!(
            "This server is read-only: only tools that read data are available. Tools that \
             change the VPS or the account (power, ISO, VNC, PTR, webhooks, traffic) need \
             `write` access, and tools that wipe data or create real orders and invoices need \
             `destructive` access: only the user can allow it {change}. If a task needs them, \
             ask the user instead of looking for workarounds."
        ),
        AccessLevel::Write => format!(
            "This server can read and change the VPS and the account, but not run destructive \
             operations (reinstall, disk replacement, PTR and webhook deletion, orders, \
             upgrades, cancellations, IP changes): they need `destructive` access, which only \
             the user can allow {change}. Power actions take effect immediately: confirm them \
             with the user when they were not explicitly requested."
        ),
        AccessLevel::Destructive => "This server can read, change and run destructive \
             operations. Reinstall and disk replacement wipe the VPS; `order_create`, \
             `order_upgrade`, `order_cancel` and `order_ip_change` create or change real \
             orders, invoices and live services (EDIS has no sandbox). These tools require \
             `confirm: true`: confirm with the user before calling them unless they explicitly \
             asked for it."
            .to_owned(),
    };
    let profile = options.profile.as_deref().unwrap_or("<profile>");
    let enabled = registry.enabled_toolsets();
    let toolsets = if registry.is_dynamic() {
        format!(
            "Toolsets are loaded on demand; enabled at start: {}. Tools of other toolsets are \
             not registered until you enable them, and tools above the access level are never \
             registered; calling them explains what to do.",
            if enabled.is_empty() {
                "none".to_owned()
            } else {
                enabled.join(", ")
            }
        )
    } else {
        format!(
            "Enabled toolsets: {}; tools of other toolsets (and above the access level) are not \
             registered, and calling them explains what enables them.",
            enabled.join(", ")
        )
    };
    let dynamic = if registry.is_dynamic() {
        "- Toolsets: tools are loaded on demand, by toolset. Call `list_toolsets` to see the \
         toolsets, then `enable_toolset` to load the tools you need (`disable_toolset` unloads \
         them); `api_search` shows the toolset of an operation. The client is notified that the \
         tool list changed; if the enabled tools do not appear in your tool list, call the same \
         operations with `api_request`.\n"
    } else {
        ""
    };
    format!(
        "EDIS Global MCP server ({level} access) for the EDIS Global hosting cabinet: the \
         Management API (KVM VPS power, OS images and ISOs, reinstall, traffic pool, VNC, \
         reverse DNS, webhooks), the Order API (services, plans, locations, balance, orders) \
         and the public Looking Glass (ping, TCP port, MTR, traceroute from EDIS nodes). Every \
         tool calls one cabinet function and returns its JSON response. {toolsets}\n\
         \n\
         - Access: {access}\n\
         - Finding operations: `api_search` searches all operations by words in English or \
         Russian (names, summaries, paths), including tools not enabled here, and tells what \
         enables them. Use it when no listed tool fits. `api_request` calls any path of the \
         `kvm`, `order` or `looking-glass` API within the server's access level; toolsets do \
         not limit it, and paths that are not in the snapshot count as destructive. Prefer \
         the dedicated tool when it is registered: it validates arguments.\n\
         {dynamic}\
         - VPS: every `kvm_*`, `ptr_*` and `hooks_*` tool needs `kvm_id`: take it from \
         `order_services` (the `kvm_id` field). The session is opened automatically and \
         renewed when it expires.\n\
         - Arguments: parameters are plain string arguments named as in the EDIS API; \
         unknown arguments are rejected. IP arguments of `ptr_*` tools are JSON-encoded: an \
         array for get and delete, an object mapping IPs to hostnames for set. `lg_*` tools \
         take `node`, a Looking Glass node hostname from `lg_locations`.\n\
         - Renamed tools: since version 0.2.0 tool names use `_` (`kvm_power_state`, not \
         `kvm-power-state`); calling an old name explains the new one.\n\
         - Filtering: operation tools and `api_request` accept an optional `jq` argument, a jq \
         filter (jaq dialect) applied to the JSON response, for example \
         `[.data[] | {{kvm_id, status}}]`. Use it to keep large responses small. Credentials \
         are redacted before the filter runs; the size limit applies to the filtered result. \
         Several outputs are returned as a JSON array, no output as `[]`. Filters cannot read \
         the environment, files or other inputs. A broken filter is reported before the \
         request is sent; a filter that fails at runtime (after the request succeeded) \
         returns an error that says so: do not repeat a request that changed data just to \
         fix the filter.\n\
         - Large responses are rejected with an error; select less with `jq`, or save the \
         response to a file with `save_to`.\n\
         - Pagination: the EDIS API returns complete lists; there are no pages.\n\
         - Local files: file arguments (`file` of `kvm_replace_disk`, `save_to`) take a path \
         (absolute, or relative to the server's working directory) inside the allowed \
         directories: {roots}. Other paths are rejected; the user can allow more directories \
         {change}. `save_to` never overwrites existing files.\n\
         - Secrets: the EDIS email and password come from the server's profile (the system \
         credential store); they are never passed in tool arguments, and `order_*` tools add \
         them themselves. If EDIS rejects the login, ask the user to run \
         `edisglobal-com-mcp auth login --profile {profile}`. Never ask the user to paste \
         passwords or other secrets into the conversation. Values that look like credentials \
         (passwords such as `pw`, `vnc_pw`, `callback_pw`, session signatures, tokens, \
         private keys, passwords in URLs) are replaced with \"[redacted]\" in every response, \
         including errors, and a note says when that happened. Do not try to recover hidden \
         values. Passwords you pass to tools (root or VNC passwords) are sent to EDIS but \
         never shown back.\n\
         - Settings: the access level, toolsets and allowed directories are set {SETTINGS_PLACE} \
         and take effect after the MCP client restarts the server.",
        level = access_name(options.max_access),
        roots = files.describe_roots(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instructions(options: &ServerOptions) -> String {
        let registry = ToolRegistry::new(options).unwrap();
        let files = FilePolicy::new(&[]).unwrap();
        server_instructions(options, &registry, &files)
    }

    #[test]
    fn instructions_depend_on_access() {
        let read = instructions(&ServerOptions::default());
        assert!(read.contains("(read-only access)"), "{read}");
        assert!(read.contains("`write` access"), "{read}");
        assert!(read.contains("auth login --profile <profile>"), "{read}");
        let destructive = instructions(&ServerOptions {
            max_access: AccessLevel::Destructive,
            profile: Some("work".into()),
            ..ServerOptions::default()
        });
        assert!(destructive.contains("`confirm: true`"), "{destructive}");
        assert!(destructive.contains("--profile work"), "{destructive}");
        assert!(!destructive.contains("list_toolsets"), "{destructive}");
        let dynamic = instructions(&ServerOptions {
            dynamic_toolsets: true,
            ..ServerOptions::default()
        });
        assert!(dynamic.contains("enabled at start: none"), "{dynamic}");
        assert!(dynamic.contains("`list_toolsets`"), "{dynamic}");
    }
}

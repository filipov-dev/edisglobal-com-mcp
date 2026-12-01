//! Реестр MCP-инструментов сервера.
//!
//! Строится из операций снимка ([`edisglobal_com_api::generated::operations`]) с
//! учётом уровня доступа профиля и включённых наборов: инструменты выше уровня и
//! вне наборов не регистрируются, поэтому не видны в `tools/list` и не вызываются.
//!
//! Кабинет — три сущности, операции диспетчируются по `api` функции:
//! - kvm — [`EdisClient::kvm_call`]: сессия открывается по `kvm_id`
//!   (идентификатор услуги VPS в кабинете); `kvm_id` уходит на открытие сессии и
//!   добавляется клиентом в форму вместе с `signature` и `valid_until`;
//! - order — [`EdisClient::order_call`]: креды инжектит клиент, агент их не передаёт;
//! - session — только внутренняя операция auth, через реестр не вызывается.
//!
//! Имя инструмента — имя функции с точкой, заменённой на дефис ([`tool_name`]):
//! точки в именах MCP-инструментов не допускаются. При вызове принимаются оба
//! написания.
//!
//! Граница безопасности `run_operation`: обязательные параметры и `confirm`
//! проверяются до запроса; у destructive-операций с `confirm` запрос не
//! отправляется, пока в аргументах нет `confirm: true` — это проверяется здесь,
//! а не на стороне EDIS.

use std::collections::BTreeSet;
use std::sync::Arc;

use edisglobal_com_api::EdisError;
use edisglobal_com_api::client::{EdisClient, KvmSession, LgMethod};
use edisglobal_com_api::generated::operations;
use edisglobal_com_api::spec::{AccessLevel, Api, FuncDef, OperationSpec};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

/// Имя инструмента для функции кабинета: точка заменяется на дефис.
pub fn tool_name(func: &str) -> String {
    func.replace('.', "-")
}

/// Набор инструментов, доступных при заданном уровне и списках наборов.
///
/// `toolsets = None` — все наборы; пустой список — ни одного.
pub fn build_tools(level: AccessLevel, toolsets: Option<&[String]>) -> Vec<Tool> {
    let allowed: Option<BTreeSet<&str>> =
        toolsets.map(|names| names.iter().map(String::as_str).collect());
    operations()
        .into_iter()
        .filter(|(operation, _)| level.allows(operation.access))
        .filter(|(operation, _)| {
            allowed
                .as_ref()
                .is_none_or(|allowed| operation_included(operation, allowed))
        })
        .map(|(operation, func)| operation_tool(&operation, &func))
        .collect()
}

fn operation_included(operation: &OperationSpec, allowed: &BTreeSet<&str>) -> bool {
    operation
        .toolset
        .as_deref()
        .is_some_and(|toolset| allowed.contains(toolset))
}

/// Инструмент операции: схема из параметров функции плюс `confirm` для опасных,
/// описание для агента с уровнем доступа.
fn operation_tool(operation: &OperationSpec, func: &FuncDef) -> Tool {
    let mut properties = JsonObject::new();
    let mut required = Vec::new();
    for param in &func.params {
        properties.insert(
            param.name.clone(),
            json!({
                "type": "string",
                "description": param.description,
            }),
        );
        if param.required {
            required.push(Value::String(param.name.clone()));
        }
    }
    if operation.confirm {
        properties.insert(
            "confirm".to_owned(),
            json!({
                "type": "boolean",
                "description": "Set to true to confirm this irreversible operation. \
                                Without it nothing is executed.",
            }),
        );
        required.push(Value::String("confirm".to_owned()));
    }
    let mut schema = JsonObject::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert("required".to_owned(), Value::Array(required));

    let mut description = String::new();
    if !operation.summary.is_empty() {
        description.push_str(operation.summary.trim());
        description.push_str("\n\n");
    }
    if !func.description.is_empty() {
        description.push_str(func.description.trim());
        description.push_str("\n\n");
    }
    description.push_str("Access: ");
    description.push_str(match operation.access {
        AccessLevel::Read => "read-only.",
        AccessLevel::Write => "write (creates or changes data).",
        // В операциях, попавших в инструменты, Internal не встречается: генератор
        // исключает его, а вызов идёт по таблице операций.
        AccessLevel::Destructive | AccessLevel::Internal => {
            "destructive (makes irreversible changes)."
        }
    });
    if operation.confirm {
        description.push_str(" Requires `confirm: true` in the arguments.");
    }
    if func.api == Api::Kvm {
        description.push_str(
            " Pass `kvm_id` (from `order-services`); the session is opened automatically.",
        );
    }
    if func.api == Api::LookingGlass {
        description.push_str(
            " Pass `node` (a Looking Glass node hostname from `lg-locations`; public API, \
             no authentication).",
        );
    }

    let summary = operation.summary.trim();
    let mut tool = Tool::new(tool_name(&func.name), description, Arc::new(schema));
    if !summary.is_empty() {
        tool.title = Some(summary.to_owned());
    }
    tool.annotations = Some(annotations(summary, operation.access));
    tool
}

/// Аннотации по уровню доступа: как у соседних серверов — чтение только для чтения,
/// запись меняет данные, destructive меняет необратимо.
fn annotations(summary: &str, access: AccessLevel) -> ToolAnnotations {
    let mut annotations = if summary.is_empty() {
        ToolAnnotations::new()
    } else {
        ToolAnnotations::with_title(summary)
    };
    annotations.read_only_hint = Some(access == AccessLevel::Read);
    annotations.destructive_hint = Some(access == AccessLevel::Destructive);
    annotations
}

/// Находит операцию с функцией по имени инструмента или имени функции.
fn find(func_or_tool: &str) -> Option<(OperationSpec, Arc<FuncDef>)> {
    operations()
        .into_iter()
        .find(|(_, func)| func.name == func_or_tool || tool_name(&func.name) == func_or_tool)
}

/// Подготовленный вызов: в какую сущность и с какими параметрами.
#[derive(Debug, Clone)]
pub enum PreparedCall {
    /// Функция kvm: путь и поля формы без служебных; `kvm_id` извлечён отдельно —
    /// по нему клиент открывает сессию и сам добавляет `signature`/`valid_until`.
    /// Multipart-функции (`kvm.replace-disk`) уходят multipart-формой, а путь к
    /// локальному файлу вынесен в `file_path` — клиент читает файл сам.
    Kvm {
        kvm_id: String,
        path: String,
        form: Vec<(String, String)>,
        multipart: bool,
        file_path: Option<String>,
    },
    /// Функция order: креды клиент добавляет сам, в форму (`json = false`) или в
    /// JSON-тело (`json = true`).
    Order {
        path: String,
        json: bool,
        multipart: bool,
        params: Vec<(String, String)>,
    },
    /// Функция Looking Glass: публичный узел `node` — параметр `node` из
    /// аргументов; GET уходит параметрами query, POST с `json` — JSON-телом.
    /// Аутентификации нет, узел проверяется клиентом по `*.edisglobal.com`.
    LookingGlass {
        node: Option<String>,
        method: LgMethod,
        path: String,
        params: Vec<(String, String)>,
        json: bool,
    },
}

/// Собирает вызов из аргументов инструмента.
///
/// Обязательные параметры отсутствуют → понятная ошибка агенту; `confirm` в запрос
/// EDIS не уходит — он проверяется отдельно.
pub fn build_call(func_or_tool: &str, args: &Map<String, Value>) -> Result<PreparedCall, String> {
    let (operation, func) =
        find(func_or_tool).ok_or_else(|| format!("unknown tool `{func_or_tool}`"))?;

    if operation.confirm {
        let confirmed = args.get("confirm").and_then(Value::as_bool);
        if confirmed != Some(true) {
            return Err(format!(
                "operation `{}` requires `confirm: true` in the arguments: nothing was executed",
                tool_name(&func.name)
            ));
        }
    }

    let mut params = Vec::new();
    for param in &func.params {
        let value = match args.get(&param.name) {
            Some(Value::Null) | None => {
                if param.required {
                    return Err(format!(
                        "parameter `{}` is required for `{}`",
                        param.name,
                        tool_name(&func.name)
                    ));
                }
                continue;
            }
            Some(value) => value,
        };
        params.push((param.name.clone(), value_to_param(value)));
    }

    match func.api {
        // Внутренние операции не попадают в операции генератора; ветка — защита
        // от нарушения контракта, а не рабочий путь.
        Api::Session => Err(format!(
            "function `{}` is internal and is not callable as a tool",
            tool_name(&func.name)
        )),
        Api::Kvm => {
            // На снимке EDIS все функции POST; иное — ошибка снимка.
            if func.method != "POST" {
                return Err(format!(
                    "function `{}`: unsupported method {}",
                    tool_name(&func.name),
                    func.method
                ));
            }
            let mut kvm_id = String::new();
            let mut file_path = None;
            let mut form = Vec::new();
            for (name, value) in params {
                match name.as_str() {
                    "kvm_id" => kvm_id = value,
                    // У multipart-функций файл — бинарная часть multipart, а не
                    // текстовая; путь к нему клиент читает с локального диска.
                    "file" if func.multipart => file_path = Some(value),
                    _ => form.push((name, value)),
                }
            }
            if kvm_id.is_empty() {
                return Err(format!(
                    "parameter `kvm_id` is required for `{}`: it opens the VPS session",
                    tool_name(&func.name)
                ));
            }
            if func.multipart && file_path.is_none() {
                return Err(format!(
                    "parameter `file` is required for `{}`",
                    tool_name(&func.name)
                ));
            }
            Ok(PreparedCall::Kvm {
                kvm_id,
                path: func.path.clone(),
                form,
                multipart: func.multipart,
                file_path,
            })
        }
        Api::Order => {
            if func.method != "POST" {
                return Err(format!(
                    "function `{}`: unsupported method {}",
                    tool_name(&func.name),
                    func.method
                ));
            }
            Ok(PreparedCall::Order {
                path: func.path.clone(),
                json: func.json,
                multipart: func.multipart,
                params,
            })
        }
        Api::LookingGlass => {
            let method = match func.method.as_str() {
                "GET" => LgMethod::Get,
                "POST" => LgMethod::Post,
                other => {
                    return Err(format!(
                        "function `{}`: unsupported method {other}",
                        tool_name(&func.name)
                    ));
                }
            };
            let mut node = String::new();
            let mut lg_params = Vec::new();
            for (name, value) in params {
                if name == "node" {
                    node = value;
                } else {
                    lg_params.push((name, value));
                }
            }
            Ok(PreparedCall::LookingGlass {
                // Пустой node — узел по умолчанию клиента (для каталога локаций
                // и адреса отправителя он не обязателен).
                node: (!node.is_empty()).then_some(node),
                method,
                path: func.path.clone(),
                params: lg_params,
                json: func.json,
            })
        }
    }
}

fn value_to_param(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(true) => "1".to_owned(),
        Value::Bool(false) => "0".to_owned(),
        // Остальные типы агенту передавать нечего: схемы инструментов описаны
        // строками, но на всякий случай сериализуем явно.
        other => other.to_string(),
    }
}

/// Клиент кабинета EDIS: один клиент несёт и сессии kvm, и order-вызовы.
pub struct ToolClients {
    pub edis: Arc<EdisClient>,
}

impl ToolClients {
    pub fn new(edis: Arc<EdisClient>) -> Self {
        Self { edis }
    }
}

/// Выполняет инструмент: подтверждение и обязательные параметры — до запроса,
/// затем вызов нужной сущности. Ошибки возвращаются текстом без секретов.
///
/// kvm-вызов при [`EdisError::SessionExpired`] один раз пере-входит и повторяет:
/// подпись могла истечь между `ensure_session` и запросом.
pub async fn run_operation(
    clients: &ToolClients,
    func_or_tool: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    match build_call(func_or_tool, args)? {
        PreparedCall::Kvm {
            kvm_id,
            path,
            form,
            multipart,
            file_path,
        } => {
            // Отправка одной из двух веток: multipart-загрузка или обычная форма.
            // Замыкание живёт в пределах match, заимствования локальны.
            async fn send(
                clients: &ToolClients,
                session: &KvmSession,
                path: &str,
                form: &[(String, String)],
                multipart: bool,
                file_path: Option<&str>,
            ) -> Result<Value, EdisError> {
                if multipart {
                    let file_path = file_path.expect("file проверен в build_call");
                    clients
                        .edis
                        .kvm_upload(session, path, form, file_path)
                        .await
                } else {
                    clients.edis.kvm_call(session, path, form).await
                }
            }
            let session: KvmSession = clients
                .edis
                .ensure_session(&kvm_id)
                .await
                .map_err(|error| error.to_string())?;
            match send(
                clients,
                &session,
                &path,
                &form,
                multipart,
                file_path.as_deref(),
            )
            .await
            {
                Err(EdisError::SessionExpired) => {
                    clients.edis.invalidate_session(&kvm_id);
                    let session = clients
                        .edis
                        .ensure_session(&kvm_id)
                        .await
                        .map_err(|error| error.to_string())?;
                    send(
                        clients,
                        &session,
                        &path,
                        &form,
                        multipart,
                        file_path.as_deref(),
                    )
                    .await
                    .map_err(|error| error.to_string())
                }
                other => other.map_err(|error| error.to_string()),
            }
        }
        PreparedCall::Order {
            path,
            json,
            multipart,
            params,
        } => clients
            .edis
            .order_call(&path, json, multipart, &params)
            .await
            .map_err(|error| error.to_string()),
        PreparedCall::LookingGlass {
            node,
            method,
            path,
            params,
            json,
        } => clients
            .edis
            .lg_call(node.as_deref(), method, &path, &params, json)
            .await
            .map_err(|error| error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use edisglobal_com_api::credentials::{CredentialStore, EdisCredentials, InMemoryStore};
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KVM_ID: &str = "kvm_100001_100001";

    fn names(level: AccessLevel, toolsets: Option<&[String]>) -> Vec<String> {
        build_tools(level, toolsets)
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    #[test]
    fn read_level_registers_only_read_tools() {
        let tools = names(AccessLevel::Read, None);
        assert!(
            tools.contains(&"order-services".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            tools.contains(&"order-balance".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            tools.contains(&"kvm-power-state".to_owned()),
            "tools: {tools:?}"
        );
        assert!(tools.contains(&"ptr-get".to_owned()), "tools: {tools:?}");
        // Looking Glass — публичный read-only toolset на любом уровне.
        assert!(tools.contains(&"lg-ping".to_owned()), "tools: {tools:?}");
        assert!(
            tools.contains(&"lg-locations".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            !tools.contains(&"kvm-power-on".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            !tools.contains(&"kvm-reinstall".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            !tools.contains(&"order-create".to_owned()),
            "tools: {tools:?}"
        );
        // auth — internal, в инструменты не попадает.
        assert!(!tools.contains(&"auth".to_owned()), "tools: {tools:?}");
    }

    #[test]
    fn write_level_opens_power_and_vnc() {
        let tools = names(AccessLevel::Write, None);
        assert!(
            tools.contains(&"kvm-power-on".to_owned()),
            "tools: {tools:?}"
        );
        assert!(tools.contains(&"kvm-reset".to_owned()), "tools: {tools:?}");
        assert!(
            tools.contains(&"kvm-mount-iso".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            tools.contains(&"kvm-vnc-enable".to_owned()),
            "tools: {tools:?}"
        );
        assert!(tools.contains(&"ptr-set".to_owned()), "tools: {tools:?}");
        assert!(
            !tools.contains(&"kvm-reinstall".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            !tools.contains(&"ptr-delete".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            !tools.contains(&"order-cancel".to_owned()),
            "tools: {tools:?}"
        );
    }

    #[test]
    fn destructive_level_opens_confirm_tools() {
        let tools = build_tools(AccessLevel::Destructive, None);
        let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        for tool_name in [
            "kvm-reinstall",
            "ptr-delete",
            "hooks-delete",
            "order-create",
            "order-upgrade",
            "order-cancel",
        ] {
            assert!(names.contains(&tool_name.to_owned()), "tools: {names:?}");
            let tool = tools.iter().find(|tool| tool.name == tool_name).unwrap();
            let annotations = tool.annotations.as_ref().expect("annotations");
            assert_eq!(annotations.read_only_hint, Some(false));
            assert_eq!(annotations.destructive_hint, Some(true));
            let required = tool
                .input_schema
                .get("required")
                .and_then(Value::as_array)
                .expect("required");
            assert!(
                required.iter().any(|value| value == "confirm"),
                "confirm not required for {}: {:?}",
                tool.name,
                tool.input_schema
            );
        }
    }

    #[test]
    fn toolsets_filter() {
        let tools = names(AccessLevel::Read, Some(&["order".to_owned()]));
        assert!(
            tools.contains(&"order-services".to_owned()),
            "tools: {tools:?}"
        );
        assert!(
            !tools.contains(&"kvm-power-state".to_owned()),
            "tools: {tools:?}"
        );
        assert!(!tools.contains(&"ptr-get".to_owned()), "tools: {tools:?}");
    }

    #[test]
    fn missing_required_param_is_reported() {
        // kvm.reinstall требует kvm_id, image и password; confirm при этом тоже
        // обязателен — но проверка confirm идёт первой.
        let error = build_call("kvm-reinstall", &Map::new()).unwrap_err();
        assert!(error.contains("confirm"), "error: {error}");
        assert!(error.contains("nothing was executed"), "error: {error}");
    }

    #[test]
    fn unknown_tool_is_reported() {
        assert!(build_call("no-such-tool", &Map::new()).is_err());
        // Внутренняя функция не вызывается как инструмент.
        assert!(build_call("auth", &Map::new()).is_err());
    }

    #[test]
    fn build_call_prepares_kvm_call() {
        let mut args = Map::new();
        args.insert("kvm_id".to_owned(), Value::String(KVM_ID.to_owned()));
        args.insert("image".to_owned(), Value::String("debian-13".to_owned()));
        args.insert("password".to_owned(), Value::String("root-pw".to_owned()));
        args.insert("confirm".to_owned(), Value::Bool(true));
        let prepared = build_call("kvm-reinstall", &args).unwrap();
        let PreparedCall::Kvm {
            kvm_id,
            path,
            form,
            multipart,
            file_path,
        } = prepared
        else {
            panic!("ожидали вызов kvm");
        };
        assert_eq!(kvm_id, KVM_ID);
        assert_eq!(path, "/kvm/v2/set/reinstall");
        assert!(!multipart, "reinstall — обычная форма");
        assert_eq!(file_path, None);
        assert_eq!(
            form,
            vec![
                ("image".to_owned(), "debian-13".to_owned()),
                ("password".to_owned(), "root-pw".to_owned())
            ]
        );
    }

    #[test]
    fn build_call_prepares_multipart_calls() {
        // Multipart-kvm: путь к файлу вынесен из form, confirm обязателен.
        let mut args = Map::new();
        args.insert("kvm_id".to_owned(), Value::String(KVM_ID.to_owned()));
        args.insert(
            "file".to_owned(),
            Value::String("/tmp/disk.qcow2".to_owned()),
        );
        args.insert("pw".to_owned(), Value::String("root-pw".to_owned()));
        args.insert("confirm".to_owned(), Value::Bool(true));
        let prepared = build_call("kvm-replace-disk", &args).unwrap();
        let PreparedCall::Kvm {
            kvm_id,
            path,
            form,
            multipart,
            file_path,
        } = prepared
        else {
            panic!("ожидали вызов kvm");
        };
        assert_eq!(kvm_id, KVM_ID);
        assert_eq!(path, "/kvm/v2/upload_qcow2");
        assert!(multipart);
        assert_eq!(file_path.as_deref(), Some("/tmp/disk.qcow2"));
        // file ушёл в file_path, в form остаётся только pw.
        assert_eq!(form, vec![("pw".to_owned(), "root-pw".to_owned())]);

        // Без confirm ничего не выполняется.
        let mut args = Map::new();
        args.insert("kvm_id".to_owned(), Value::String(KVM_ID.to_owned()));
        args.insert(
            "file".to_owned(),
            Value::String("/tmp/disk.qcow2".to_owned()),
        );
        args.insert("pw".to_owned(), Value::String("root-pw".to_owned()));
        let error = build_call("kvm-replace-disk", &args).unwrap_err();
        assert!(error.contains("confirm"), "error: {error}");

        // Multipart-order: order остаётся текстовым параметром.
        let mut args = Map::new();
        args.insert(
            "order".to_owned(),
            Value::String(r#"{"oldip":"198.51.100.1","serviceid":123456}"#.to_owned()),
        );
        args.insert("confirm".to_owned(), Value::Bool(true));
        let prepared = build_call("order-ip-change", &args).unwrap();
        let PreparedCall::Order {
            path,
            json,
            multipart,
            params,
        } = prepared
        else {
            panic!("ожидали вызов order");
        };
        assert_eq!(path, "/kvm/v2/add/standard_ip_change");
        assert!(!json);
        assert!(multipart);
        assert_eq!(params.len(), 1);
    }

    #[test]
    fn build_call_prepares_order_form_and_json() {
        // Форма: order.products несёт location_id.
        let mut args = Map::new();
        args.insert("location_id".to_owned(), Value::String("01".to_owned()));
        let prepared = build_call("order-products", &args).unwrap();
        let PreparedCall::Order {
            path,
            json,
            multipart: _,
            params,
        } = prepared
        else {
            panic!("ожидали вызов order");
        };
        assert_eq!(path, "/kvm/v2/get/products");
        assert!(!json);
        assert_eq!(params, vec![("location_id".to_owned(), "01".to_owned())]);

        // JSON-тело: order.upgrade; kvm_id остаётся обычным параметром тела.
        let mut args = Map::new();
        args.insert("kvmid".to_owned(), Value::String(KVM_ID.to_owned()));
        args.insert("newpid".to_owned(), Value::Number(1502.into()));
        args.insert(
            "newbillingcycle".to_owned(),
            Value::String("monthly".to_owned()),
        );
        args.insert(
            "newpaymentmethod".to_owned(),
            Value::String("creditcard".to_owned()),
        );
        args.insert("confirm".to_owned(), Value::Bool(true));
        let prepared = build_call("order-upgrade", &args).unwrap();
        let PreparedCall::Order {
            path,
            json,
            multipart: _,
            params,
        } = prepared
        else {
            panic!("ожидали вызов order");
        };
        assert_eq!(path, "/kvm/v2/add/upgrade");
        assert!(json);
        assert_eq!(params.len(), 4, "params: {params:?}");
    }

    #[test]
    fn kvm_without_kvm_id_is_rejected() {
        let mut args = Map::new();
        args.insert("image".to_owned(), Value::String("debian-13".to_owned()));
        let error = build_call("kvm-reinstall", &args).unwrap_err();
        // Сначала confirm, потом kvm_id: confirm пропущен.
        assert!(error.contains("confirm"), "error: {error}");
        let mut args = Map::new();
        args.insert("confirm".to_owned(), Value::Bool(true));
        let error = build_call("kvm-power-state", &args).unwrap_err();
        assert!(error.contains("kvm_id"), "error: {error}");
    }

    #[test]
    fn build_call_prepares_looking_glass_calls() {
        // GET: node извлечён, остальные параметры уходят в query.
        let mut args = Map::new();
        args.insert(
            "node".to_owned(),
            Value::String("at.edisglobal.com".to_owned()),
        );
        args.insert("target".to_owned(), Value::String("1.1.1.1".to_owned()));
        args.insert("family".to_owned(), Value::String("4".to_owned()));
        let prepared = build_call("lg-ping", &args).unwrap();
        let PreparedCall::LookingGlass {
            node,
            method,
            path,
            params,
            json,
        } = prepared
        else {
            panic!("ожидали вызов looking-glass");
        };
        assert_eq!(node.as_deref(), Some("at.edisglobal.com"));
        assert!(matches!(method, LgMethod::Get));
        assert_eq!(path, "/api/v1/ping");
        assert_eq!(
            params,
            vec![
                ("target".to_owned(), "1.1.1.1".to_owned()),
                ("family".to_owned(), "4".to_owned())
            ]
        );
        assert!(!json);

        // POST JSON: lg.probes, все body-параметры обязательны.
        let mut args = Map::new();
        args.insert(
            "node".to_owned(),
            Value::String("at.edisglobal.com".to_owned()),
        );
        args.insert("target".to_owned(), Value::String("1.1.1.1".to_owned()));
        args.insert("test".to_owned(), Value::String("mtr".to_owned()));
        args.insert("family".to_owned(), Value::String("4".to_owned()));
        let prepared = build_call("lg-probes", &args).unwrap();
        let PreparedCall::LookingGlass {
            node,
            method,
            json,
            params,
            ..
        } = prepared
        else {
            panic!("ожидали вызов looking-glass");
        };
        assert_eq!(node.as_deref(), Some("at.edisglobal.com"));
        assert!(matches!(method, LgMethod::Post));
        assert!(json);
        assert_eq!(params.len(), 3, "params: {params:?}");

        // node опционален у lg.locations: None — узел по умолчанию клиента.
        let prepared = build_call("lg-locations", &Map::new()).unwrap();
        let PreparedCall::LookingGlass { node, .. } = prepared else {
            panic!("ожидали вызов looking-glass");
        };
        assert_eq!(node, None);
    }

    /// Полная цепочка kvm-вызова: auth отдаёт сессию, kvm-запрос без подписи
    /// получает 401, реестр пере-входит и повторяет — инструмент отвечает.
    #[tokio::test]
    async fn run_operation_reauths_and_retries_after_session_loss() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;

        // Auth: свежая сессия с тестовой подписью (первый ответ — старая, второй — новая).
        // api_host — адрес мока со схемой: kvm-запросы теста идут в wiremock.
        let api_host = session_server.uri();
        for signature in ["SIG-OLD", "SIG-NEW"] {
            let api_host = api_host.clone();
            Mock::given(method("POST"))
                .and(path("/kvm/v2/get/auth"))
                .respond_with(move |_req: &wiremock::Request| {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "status": "success",
                        "data": {
                            "kvm_100001_100001": {
                                "api_host": api_host,
                                "kvm_id": KVM_ID,
                                "signature": signature,
                                "valid_until": 4102444800i64,
                                "suspended": "n"
                            }
                        }
                    }))
                })
                .up_to_n_times(1)
                .mount(&session_server)
                .await;
        }
        // kvm-запрос: со старой подписью — 401 (потеря сессии), с новой — ответ.
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/power"))
            .respond_with(|req: &wiremock::Request| {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                if body.contains("signature=SIG-NEW") {
                    ResponseTemplate::new(200).set_body_json(json!({"status": "success"}))
                } else {
                    ResponseTemplate::new(401)
                }
            })
            .mount(&session_server)
            .await;

        let store: Arc<dyn CredentialStore> = Arc::new(InMemoryStore::new());
        store
            .save(
                "default",
                &EdisCredentials::new("tester@example.com", "test-password-1"),
            )
            .unwrap();
        let edis = EdisClient::with_kvm_suffix(
            session_server.uri().parse().unwrap(),
            order_server.uri().parse().unwrap(),
            store,
            "default".to_owned(),
            1024 * 1024,
            "127.0.0.1",
        )
        .unwrap();
        let clients = ToolClients::new(Arc::new(edis));

        let mut args = Map::new();
        args.insert("kvm_id".to_owned(), Value::String(KVM_ID.to_owned()));
        let value = run_operation(&clients, "kvm-power-state", &args)
            .await
            .unwrap();
        assert_eq!(value["status"], "success");
    }

    /// Looking Glass — публичный API: вызов работает и без учётных данных
    /// в хранилище, сессии kvm не открываются.
    #[tokio::test]
    async fn run_operation_calls_looking_glass_without_credentials() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/locations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "locations": [{"node": "at.edisglobal.com"}]
            })))
            .mount(&session_server)
            .await;

        // Хранилище пусто: креды Looking Glass не нужны.
        let edis = EdisClient::with_kvm_suffix(
            session_server.uri().parse().unwrap(),
            order_server.uri().parse().unwrap(),
            Arc::new(InMemoryStore::new()),
            "default".to_owned(),
            1024 * 1024,
            "127.0.0.1",
        )
        .unwrap();
        let clients = ToolClients::new(Arc::new(edis));

        // node = адрес мока: суффикс-оверрайд тестового клиента его пропускает;
        // без node ушёл бы дефолтный публичный узел — сеть в тестах не трогаем.
        let mut args = Map::new();
        args.insert("node".to_owned(), Value::String(session_server.uri()));
        let value = run_operation(&clients, "lg-locations", &args)
            .await
            .unwrap();
        assert!(
            value["locations"].is_object() || value["locations"].is_array(),
            "{value}"
        );
        // Запросов к order-базе не было: lg уходит на узел из node.
        assert_eq!(order_server.received_requests().await.unwrap().len(), 0);
    }

    #[test]
    fn confirm_refuses_without_running_client() {
        tokio_runtime_block_on(async {
            let store: Arc<dyn CredentialStore> = Arc::new(InMemoryStore::new());
            store
                .save(
                    "default",
                    &EdisCredentials::new("tester@example.com", "test-password-1"),
                )
                .unwrap();
            let edis = EdisClient::new(
                "https://session.edisglobal.com".parse().unwrap(),
                "https://order.edisglobal.com".parse().unwrap(),
                store,
                "default".to_owned(),
                1024 * 1024,
            )
            .unwrap();
            let clients = ToolClients::new(Arc::new(edis));
            let mut args = Map::new();
            args.insert("kvm_id".to_owned(), Value::String(KVM_ID.to_owned()));
            args.insert("image".to_owned(), Value::String("debian-13".to_owned()));
            args.insert("password".to_owned(), Value::String("root-pw".to_owned()));
            let error = run_operation(&clients, "kvm-reinstall", &args)
                .await
                .unwrap_err();
            assert!(error.contains("confirm"), "error: {error}");
        });
    }

    /// Блокирующее ожидание одного async-вызова в синхронном тесте.
    fn tokio_runtime_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(future)
    }
}

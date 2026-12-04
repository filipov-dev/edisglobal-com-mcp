//! Инструмент `api_request`: запрос к любому пути API кабинета в пределах уровня доступа.
//!
//! Нужен, когда инструмент операции выключен (набор не включён) или функции нет в снимке.
//! Аргументы: `api` (`kvm`, `order`, `looking-glass`), `path`, параметры запроса объектом
//! `params`, для kvm — `kvm_id`, для Looking Glass — `node` и `method`.
//!
//! Уровень доступа запроса — уровень операции снимка с той же сущностью и путём
//! (`find_route`); путь, которого нет в снимке, считается разрушительным: что он делает,
//! сервер не знает. Разрушительный запрос требует `confirm: true`, как инструменты опасных
//! операций. Наборы инструментов `api_request` не ограничивают.
//!
//! Ограничения:
//! - путь аутентификации (`/kvm/v2/get/auth`) не вызывается: сессии ведёт сервер;
//! - multipart-функции (загрузка qcow2, смена IP) вызываются только своими инструментами:
//!   там файл проверяет политика файлов, а форма собирается по снимку;
//! - служебные поля (`signature`, `valid_until`, `email`, `pw`) в `params` не принимаются:
//!   их добавляет клиент;
//! - хосты и префиксы путей проверяет клиент EDIS (`*.edisglobal.com`, `/kvm/v2/...`,
//!   `/api/v1/...`).

use std::sync::Arc;

use edisglobal_com_api::LgMethod;
use edisglobal_com_api::is_plain_path;
use edisglobal_com_api::spec::{AUTH_PATH, AccessLevel, Api, find_route};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::jq::add_jq_argument;
use crate::registry::{access_hint, access_name, object};
use crate::request::{
    CONFIRM_ARG, Prepared, add_save_to_argument, check_confirm, lg_method, value_to_param,
};

/// Имя инструмента.
pub const API_REQUEST_TOOL: &str = "api_request";

const ARGUMENTS: &[&str] = &[
    "api",
    "path",
    "kvm_id",
    "node",
    "method",
    "json",
    "params",
    CONFIRM_ARG,
];

/// Поля, которые добавляет клиент: агент их не передаёт.
const RESERVED_PARAMS: &[&str] = &[
    "signature",
    "valid_until",
    "kvm_id",
    "email",
    "pw",
    "api_host",
];

/// Описание инструмента; аннотации — по максимальному уровню сервера.
pub fn api_request_tool(max_access: AccessLevel) -> Tool {
    let mut schema = object(json!({
        "type": "object",
        "properties": {
            "api": {
                "type": "string",
                "enum": ["kvm", "order", "looking-glass"],
                "description": "Which EDIS API to call: `kvm` (Management API, per VPS), `order` \
                    (Order API) or `looking-glass` (public network diagnostics)."
            },
            "path": {
                "type": "string",
                "description": "Request path, e.g. `/kvm/v2/get/power` (kvm), \
                    `/kvm/v2/get/services` (order) or `/api/v1/ping` (looking-glass); see \
                    `api_search`."
            },
            "kvm_id": {
                "type": "string",
                "description": "KVM VPS id (from `order_services`); required for `api: kvm`."
            },
            "node": {
                "type": "string",
                "description": "Looking Glass node hostname (from `lg_locations`); for \
                    `api: looking-glass`, the default node when omitted."
            },
            "method": {
                "type": "string",
                "enum": ["GET", "POST"],
                "description": "HTTP method for `api: looking-glass` (default: as in the \
                    snapshot, else GET). The kvm and order APIs always use POST."
            },
            "json": {
                "type": "boolean",
                "description": "Send `params` as a JSON body instead of a form (order and \
                    looking-glass; default: as in the snapshot)."
            },
            "params": {
                "type": "object",
                "description": "Request parameters (form fields, JSON body fields or query \
                    parameters) as an object of strings, numbers or booleans. Credentials and \
                    session fields are added by the server.",
                "additionalProperties": true
            },
            "confirm": {
                "type": "boolean",
                "description": "Required (`true`) for destructive requests, including paths \
                    that are not in the snapshot. Ask the user first."
            }
        },
        "required": ["api", "path"],
        "additionalProperties": false
    }));
    add_jq_argument(&mut schema);
    add_save_to_argument(&mut schema);
    let description = format!(
        "Call any EDIS Global API path within this server's access level ({level}). Use it \
         when no registered tool fits (for example, its toolset is not enabled); prefer the \
         dedicated tool when it exists: it validates arguments. The access level of a request \
         is the level of the snapshot operation with the same API and path (see \
         `api_search`); paths that are not in the snapshot count as destructive and need \
         `confirm: true`. The session (kvm), credentials (order) and node checks are handled \
         by the server. Disk upload and IP change (multipart) are available only through \
         their tools.\n\nAccess: up to {level}.",
        level = access_name(max_access)
    );
    let mut tool = Tool::new(API_REQUEST_TOOL, description, Arc::new(schema));
    tool.title = Some("EDIS API request".to_owned());
    let annotations = ToolAnnotations::with_title("EDIS API request").open_world(true);
    tool.annotations = Some(match max_access {
        AccessLevel::Read => annotations.read_only(true),
        AccessLevel::Write => annotations.read_only(false).destructive(false),
        AccessLevel::Destructive => annotations.read_only(false).destructive(true),
    });
    tool
}

/// Собирает вызов `api_request` (без `jq` и `save_to`) и проверяет уровень доступа.
pub fn build(args: &JsonObject, max_access: AccessLevel) -> Result<Prepared, ToolError> {
    if let Some(key) = args.keys().find(|key| !ARGUMENTS.contains(&key.as_str())) {
        return Err(ToolError::new(format!(
            "unknown argument `{key}`; allowed arguments: {}, `jq`, `save_to`",
            ARGUMENTS
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let api_name = required_string(args, "api")?;
    let api = Api::parse(api_name).ok_or_else(|| {
        ToolError::new(format!(
            "unknown api `{api_name}`; use `kvm`, `order` or `looking-glass`"
        ))
    })?;
    let path = required_string(args, "path")?;
    // Процентное кодирование, `.`-сегменты и прочие символы запрещены до сравнения со
    // снимком: URL-парсер и сервер EDIS раскодировали бы `actio%6E` или `%2e%2e`, и путь
    // обошёл бы уровень доступа, запрет auth и multipart (см. `is_plain_path`).
    if !is_plain_path(path) {
        return Err(ToolError::new(
            "argument `path` must be a plain absolute path such as `/kvm/v2/get/power`: ASCII \
             letters, digits, `_`, `-` and `.` between single slashes, without percent-encoding, \
             `.` or `..` segments, a trailing slash, a query string or a fragment (pass \
             parameters in `params`)",
        ));
    }
    if path.eq_ignore_ascii_case(AUTH_PATH) {
        return Err(ToolError::new(
            "the authentication path is managed by the server and cannot be called; kvm \
             sessions are opened automatically from `kvm_id`",
        ));
    }
    let route = find_route(api, path);
    // Регистр пути сервер может не различать: multipart-маршрут под другим регистром тоже
    // отклоняется (иначе он ушёл бы формой как путь вне снимка).
    let multipart = edisglobal_com_api::spec::operations()
        .iter()
        .find(|op| op.api == api && op.multipart && op.path.eq_ignore_ascii_case(path));
    if let Some(op) = multipart {
        return Err(ToolError::new(format!(
            "`{path}` uploads a multipart form; call `{}` instead",
            op.tool_name
        )));
    }
    let level = route.map_or(AccessLevel::Destructive, |op| op.access);
    if !max_access.allows(level) {
        let what = match route {
            Some(op) => format!(
                "it is the `{}` operation ({} access)",
                op.tool_name,
                access_name(level)
            ),
            None => "the path is not in the snapshot, so it counts as destructive".to_owned(),
        };
        return Err(ToolError::new(format!(
            "this request is not allowed: {what}, and the server runs with {} access. Ask the \
             user to {} if this is intended",
            access_name(max_access),
            access_hint(level)
        )));
    }
    if level == AccessLevel::Destructive {
        check_confirm(API_REQUEST_TOOL, args)?;
    }

    let params = parse_params(args)?;
    let json = optional_bool(args, "json")?;
    let node = optional_string(args, "node")?;
    let method = optional_string(args, "method")?;
    let kvm_id = optional_string(args, "kvm_id")?;
    let only_for = |name: &str, value: bool, target: &str| {
        if value {
            Err(ToolError::new(format!(
                "argument `{name}` applies only to `api: {target}`"
            )))
        } else {
            Ok(())
        }
    };
    match api {
        Api::Session => Err(ToolError::new("the session API cannot be called")),
        Api::Kvm => {
            only_for("node", node.is_some(), "looking-glass")?;
            only_for("method", method.is_some(), "looking-glass")?;
            only_for("json", json.is_some(), "order` or `looking-glass")?;
            let kvm_id = kvm_id.filter(|id| !id.trim().is_empty()).ok_or_else(|| {
                ToolError::new(
                    "argument `kvm_id` is required for `api: kvm` (take it from \
                         `order_services`)",
                )
            })?;
            Ok(Prepared::Kvm {
                kvm_id: kvm_id.to_owned(),
                path: path.to_owned(),
                form: params,
                file: None,
            })
        }
        Api::Order => {
            only_for("node", node.is_some(), "looking-glass")?;
            only_for("method", method.is_some(), "looking-glass")?;
            only_for("kvm_id", kvm_id.is_some(), "kvm")?;
            Ok(Prepared::Order {
                path: path.to_owned(),
                json: json.unwrap_or_else(|| route.is_some_and(|op| op.json)),
                multipart: false,
                params,
            })
        }
        Api::LookingGlass => {
            only_for("kvm_id", kvm_id.is_some(), "kvm")?;
            let method = match method {
                None => route.map_or(LgMethod::Get, |op| lg_method(op.method)),
                Some("GET") => LgMethod::Get,
                Some("POST") => LgMethod::Post,
                Some(other) => {
                    return Err(ToolError::new(format!(
                        "argument `method` must be `GET` or `POST`, got `{other}`"
                    )));
                }
            };
            Ok(Prepared::LookingGlass {
                node: node
                    .filter(|node| !node.trim().is_empty())
                    .map(str::to_owned),
                method,
                path: path.to_owned(),
                params,
                json: json.unwrap_or(method == LgMethod::Post),
            })
        }
    }
}

fn parse_params(args: &JsonObject) -> Result<Vec<(String, String)>, ToolError> {
    let map = match args.get("params") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(map)) => map,
        Some(_) => return Err(ToolError::new("argument `params` must be a JSON object")),
    };
    let mut params = Vec::with_capacity(map.len());
    for (name, value) in map {
        if RESERVED_PARAMS.contains(&name.as_str()) {
            return Err(ToolError::new(format!(
                "parameter `{name}` is added by the server and cannot be passed in `params`{}",
                if name == "kvm_id" {
                    "; use the `kvm_id` argument"
                } else {
                    ""
                }
            )));
        }
        if value.is_null() {
            continue;
        }
        params.push((name.clone(), value_to_param(value)));
    }
    Ok(params)
}

fn required_string<'a>(args: &'a JsonObject, name: &str) -> Result<&'a str, ToolError> {
    optional_string(args, name)?
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ToolError::new(format!("missing required argument `{name}`")))
}

fn optional_string<'a>(args: &'a JsonObject, name: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.trim())),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a string"
        ))),
    }
}

fn optional_bool(args: &JsonObject, name: &str) -> Result<Option<bool>, ToolError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a boolean"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(value: Value, level: AccessLevel) -> Result<Prepared, ToolError> {
        build(&object(value), level)
    }

    #[test]
    fn levels_follow_the_snapshot() {
        let prepared = run(
            json!({"api": "kvm", "path": "/kvm/v2/get/power", "kvm_id": "k"}),
            AccessLevel::Read,
        )
        .unwrap();
        assert_eq!(
            prepared,
            Prepared::Kvm {
                kvm_id: "k".into(),
                path: "/kvm/v2/get/power".into(),
                form: Vec::new(),
                file: None,
            }
        );
        let err = run(
            json!({"api": "kvm", "path": "/kvm/v2/set/poweron", "kvm_id": "k"}),
            AccessLevel::Read,
        )
        .unwrap_err();
        assert!(err.message().contains("`kvm_power_on` operation"), "{err}");
        assert!(err.message().contains("`write` access"), "{err}");

        // Путь вне снимка — разрушительный и требует подтверждения.
        let unknown = json!({"api": "kvm", "path": "/kvm/v2/set/unknown", "kvm_id": "k"});
        let err = run(unknown.clone(), AccessLevel::Write).unwrap_err();
        assert!(err.message().contains("not in the snapshot"), "{err}");
        let err = run(unknown.clone(), AccessLevel::Destructive).unwrap_err();
        assert!(err.message().contains("`confirm: true`"), "{err}");
        let mut confirmed = unknown;
        confirmed["confirm"] = json!(true);
        assert!(run(confirmed, AccessLevel::Destructive).is_ok());
    }

    #[test]
    fn order_and_looking_glass_defaults() {
        match run(
            json!({"api": "order", "path": "/kvm/v2/get/services"}),
            AccessLevel::Read,
        )
        .unwrap()
        {
            Prepared::Order { json, .. } => assert!(json),
            other => panic!("{other:?}"),
        }
        match run(
            json!({"api": "looking-glass", "path": "/api/v1/ping", "node": "at.edisglobal.com",
                   "params": {"target": "example.com", "family": 4}}),
            AccessLevel::Read,
        )
        .unwrap()
        {
            Prepared::LookingGlass {
                node,
                method,
                params,
                json,
                ..
            } => {
                assert_eq!(node.as_deref(), Some("at.edisglobal.com"));
                assert_eq!(method, LgMethod::Get);
                assert!(!json);
                assert!(params.contains(&("family".into(), "4".into())));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Процентное кодирование и нормализуемые пути не проходят сравнение со снимком под
    /// чужим видом: `poweo%6E` — это `poweron` (запись), `%2e%2e` — `..`.
    #[test]
    fn encoded_paths_cannot_bypass_the_level() {
        for path in [
            "/kvm/v2/set/powero%6E",
            "/kvm/v2/set/%70oweron",
            "/kvm/v2/get/%2e%2e/set/poweron",
            "/kvm/v2/%2e%2e/v2/get/auth",
            "/kvm/v2/get/aut%68",
            "/kvm/v2/upload%5Fqcow2",
            "/kvm/v2/./set/poweron",
            "/kvm/v2//set/poweron",
            "/kvm/v2/set/poweron/",
            "/kvm/v2/set/poweron%2F",
        ] {
            let call = json!({"api": "kvm", "path": path, "kvm_id": "k", "confirm": true});
            let err = run(call, AccessLevel::Destructive).unwrap_err().to_string();
            assert!(err.contains("plain absolute path"), "{path}: {err}");
        }
        let err = run(
            json!({"api": "order", "path": "/kvm/v2/get/servic%65s"}),
            AccessLevel::Read,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("percent-encoding"), "{err}");
    }

    #[test]
    fn bad_requests_are_rejected() {
        for (input, expected) in [
            (json!({"path": "/x"}), "missing required argument `api`"),
            (json!({"api": "session", "path": "/x"}), "unknown api"),
            (json!({"api": "kvm", "path": "kvm/v2"}), "absolute path"),
            (
                json!({"api": "kvm", "path": "/kvm/v2/../x"}),
                "absolute path",
            ),
            (
                json!({"api": "kvm", "path": "/kvm/v2/get/auth"}),
                "authentication path",
            ),
            (
                json!({"api": "kvm", "path": "/KVM/v2/get/Auth"}),
                "authentication path",
            ),
            (
                json!({"api": "kvm", "path": "/kvm/v2/UPLOAD_qcow2", "kvm_id": "k"}),
                "call `kvm_replace_disk`",
            ),
            (
                json!({"api": "kvm", "path": "/kvm/v2/upload_qcow2", "kvm_id": "k"}),
                "call `kvm_replace_disk`",
            ),
            (
                json!({"api": "kvm", "path": "/kvm/v2/get/power"}),
                "`kvm_id` is required",
            ),
            (
                json!({"api": "kvm", "path": "/kvm/v2/get/power", "kvm_id": "k",
                       "params": {"signature": "x"}}),
                "added by the server",
            ),
            (
                json!({"api": "order", "path": "/kvm/v2/get/services", "params": {"pw": "x"}}),
                "added by the server",
            ),
            (
                json!({"api": "order", "path": "/kvm/v2/get/services", "node": "x"}),
                "only to `api: looking-glass`",
            ),
            (
                json!({"api": "kvm", "path": "/x", "body": {}}),
                "unknown argument `body`",
            ),
            (
                json!({"api": "order", "path": "/kvm/v2/get/services", "params": []}),
                "must be a JSON object",
            ),
        ] {
            let err = run(input.clone(), AccessLevel::Destructive).unwrap_err();
            assert!(err.message().contains(expected), "{input}: {err}");
        }
    }

    #[test]
    fn annotations_follow_the_access_level() {
        let read = api_request_tool(AccessLevel::Read);
        assert_eq!(read.annotations.unwrap().read_only_hint, Some(true));
        let destructive = api_request_tool(AccessLevel::Destructive);
        assert_eq!(
            destructive.annotations.unwrap().destructive_hint,
            Some(true)
        );
        assert!(destructive.input_schema["properties"].get("jq").is_some());
        assert!(
            destructive.input_schema["properties"]
                .get("save_to")
                .is_some()
        );
    }
}

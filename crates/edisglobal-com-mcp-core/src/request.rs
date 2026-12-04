//! Сборка вызова кабинета из аргументов инструмента и его отправка.
//!
//! Кабинет — три сущности, вызов диспетчируется по `api` операции:
//! - kvm — [`EdisClient::kvm_call`]: сессия открывается по `kvm_id` (идентификатор услуги
//!   VPS в кабинете); `signature`, `kvm_id` и `valid_until` клиент добавляет в форму сам.
//!   Multipart-операция (`kvm_replace_disk`) уходит [`EdisClient::kvm_upload`]: путь к
//!   файлу проверяет политика файлов ([`FilePolicy::check_read`]);
//! - order — [`EdisClient::order_call`]: email и пароль клиент добавляет сам, агент их не
//!   передаёт;
//! - looking-glass — [`EdisClient::lg_call`]: публичный узел `node`, без аутентификации.
//!
//! Граница безопасности: неизвестные аргументы, обязательные параметры и `confirm`
//! проверяются здесь, до запроса. У операций с `confirm` запрос не отправляется, пока в
//! аргументах нет `confirm: true`.

use std::path::PathBuf;

use edisglobal_com_api::spec::{Api, HttpMethod, OperationDef, ParamKind};
use edisglobal_com_api::{EdisClient, EdisError, KvmSession, LgMethod};
use rmcp::model::JsonObject;
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::files::FilePolicy;

/// Аргумент «сохранить ответ в файл».
pub const SAVE_TO_ARG: &str = "save_to";

/// Аргумент подтверждения опасной операции.
pub const CONFIRM_ARG: &str = "confirm";

/// Описание аргумента `save_to` в схеме инструмента.
const SAVE_TO_DESCRIPTION: &str = "Optional path of a new local file to save the JSON response \
    to instead of returning it (absolute, or relative to the server's working directory). The \
    directory must exist and be inside the directories allowed by the server; existing files \
    are never overwritten. The `jq` filter, if given, is applied first.";

/// Добавляет необязательный аргумент `save_to` в схему инструмента.
pub fn add_save_to_argument(schema: &mut JsonObject) {
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.insert(
            SAVE_TO_ARG.to_owned(),
            json!({"type": "string", "description": SAVE_TO_DESCRIPTION}),
        );
    }
}

/// Извлекает и проверяет `save_to`: путь нового файла внутри разрешённых корней. Проверка —
/// до запроса, чтобы ошибка в пути не появлялась после выполненной записи.
pub fn take_save_to(
    args: &mut JsonObject,
    files: &FilePolicy,
) -> Result<Option<PathBuf>, ToolError> {
    match args.remove(SAVE_TO_ARG) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(path)) => files
            .check_write(&path)
            .map(Some)
            .map_err(|err| ToolError::new(format!("argument `{SAVE_TO_ARG}`: {err}"))),
        Some(_) => Err(ToolError::new(format!(
            "argument `{SAVE_TO_ARG}` must be a string with a file path"
        ))),
    }
}

/// Подготовленный вызов: в какую сущность и с какими параметрами.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepared {
    /// Функция kvm: путь и поля формы без служебных; по `kvm_id` клиент открывает сессию.
    /// `file` — проверенный путь к локальному файлу multipart-загрузки.
    Kvm {
        kvm_id: String,
        path: String,
        form: Vec<(String, String)>,
        file: Option<PathBuf>,
    },
    /// Функция order: учётные данные клиент добавляет сам, в форму (`json = false`),
    /// в JSON-тело (`json = true`) или multipart-формой.
    Order {
        path: String,
        json: bool,
        multipart: bool,
        params: Vec<(String, String)>,
    },
    /// Функция Looking Glass: узел `node` (`None` — узел по умолчанию клиента).
    LookingGlass {
        node: Option<String>,
        method: LgMethod,
        path: String,
        params: Vec<(String, String)>,
        json: bool,
    },
}

/// Собирает вызов операции из аргументов инструмента (без `jq` и `save_to`: их сервер
/// забирает раньше).
pub fn build_call(
    op: &'static OperationDef,
    args: &JsonObject,
    files: &FilePolicy,
) -> Result<Prepared, ToolError> {
    for key in args.keys() {
        let known = op.param(key).is_some() || (op.confirm && key == CONFIRM_ARG);
        if !known {
            let mut allowed: Vec<&str> = op.params.iter().map(|param| param.name).collect();
            if op.confirm {
                allowed.push(CONFIRM_ARG);
            }
            allowed.extend(["jq", SAVE_TO_ARG]);
            return Err(ToolError::new(format!(
                "unknown argument `{key}` for `{}`; allowed arguments: {}",
                op.tool_name,
                allowed
                    .iter()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    }
    if op.confirm {
        check_confirm(op.tool_name, args)?;
    }
    let mut params = Vec::new();
    let mut file = None;
    for param in op.params {
        let value = match args.get(param.name) {
            None | Some(Value::Null) => {
                if param.required {
                    return Err(ToolError::new(format!(
                        "missing required argument `{}` for `{}`",
                        param.name, op.tool_name
                    )));
                }
                continue;
            }
            Some(value) => value,
        };
        let text = value_to_param(value);
        if param.kind == ParamKind::File {
            let checked = files
                .check_read(&text)
                .map_err(|err| ToolError::new(format!("argument `{}`: {err}", param.name)))?;
            file = Some(checked);
            continue;
        }
        params.push((param.name.to_owned(), text));
    }
    match op.api {
        Api::Session => Err(ToolError::new(format!(
            "operation `{}` is internal and cannot be called",
            op.tool_name
        ))),
        Api::Kvm => {
            let mut kvm_id = String::new();
            let mut form = Vec::new();
            for (name, value) in params {
                if name == "kvm_id" {
                    kvm_id = value;
                } else {
                    form.push((name, value));
                }
            }
            if kvm_id.trim().is_empty() {
                return Err(ToolError::new(format!(
                    "argument `kvm_id` is required for `{}`: it opens the VPS session (take it \
                     from `order_services`)",
                    op.tool_name
                )));
            }
            if op.multipart && file.is_none() {
                return Err(ToolError::new(format!(
                    "argument `file` is required for `{}`",
                    op.tool_name
                )));
            }
            Ok(Prepared::Kvm {
                kvm_id,
                path: op.path.to_owned(),
                form,
                file,
            })
        }
        Api::Order => Ok(Prepared::Order {
            path: op.path.to_owned(),
            json: op.json,
            multipart: op.multipart,
            params,
        }),
        Api::LookingGlass => {
            let mut node = None;
            let mut rest = Vec::new();
            for (name, value) in params {
                if name == "node" {
                    node = Some(value).filter(|node| !node.trim().is_empty());
                } else {
                    rest.push((name, value));
                }
            }
            Ok(Prepared::LookingGlass {
                node,
                method: lg_method(op.method),
                path: op.path.to_owned(),
                params: rest,
                json: op.json,
            })
        }
    }
}

/// Проверяет `confirm: true`.
pub fn check_confirm(tool: &str, args: &JsonObject) -> Result<(), ToolError> {
    match args.get(CONFIRM_ARG) {
        Some(Value::Bool(true)) => Ok(()),
        _ => Err(ToolError::new(format!(
            "`{tool}` makes irreversible changes and requires `confirm: true` in the arguments; \
             nothing was executed. Ask the user to confirm first"
        ))),
    }
}

/// Метод Looking Glass по методу функции.
pub fn lg_method(method: HttpMethod) -> LgMethod {
    match method {
        HttpMethod::Get => LgMethod::Get,
        HttpMethod::Post | HttpMethod::Delete => LgMethod::Post,
    }
}

/// Значение аргумента как строка параметра EDIS. Схемы описывают параметры строками, но
/// агент может передать число, логическое значение или JSON (PTR: массив и объект IP).
pub fn value_to_param(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(true) => "1".to_owned(),
        Value::Bool(false) => "0".to_owned(),
        other => other.to_string(),
    }
}

/// Отправляет подготовленный вызов. kvm-вызов при [`EdisError::SessionExpired`] один раз
/// открывает сессию заново и повторяет: подпись могла истечь между `ensure_session` и
/// запросом.
pub async fn send(client: &EdisClient, prepared: &Prepared) -> Result<Value, EdisError> {
    match prepared {
        Prepared::Kvm {
            kvm_id,
            path,
            form,
            file,
        } => {
            let session = client.ensure_session(kvm_id).await?;
            match send_kvm(client, &session, path, form, file.as_ref()).await {
                Err(EdisError::SessionExpired) => {
                    client.invalidate_session(kvm_id);
                    let session = client.ensure_session(kvm_id).await?;
                    send_kvm(client, &session, path, form, file.as_ref()).await
                }
                other => other,
            }
        }
        Prepared::Order {
            path,
            json,
            multipart,
            params,
        } => client.order_call(path, *json, *multipart, params).await,
        Prepared::LookingGlass {
            node,
            method,
            path,
            params,
            json,
        } => {
            client
                .lg_call(node.as_deref(), *method, path, params, *json)
                .await
        }
    }
}

async fn send_kvm(
    client: &EdisClient,
    session: &KvmSession,
    path: &str,
    form: &[(String, String)],
    file: Option<&PathBuf>,
) -> Result<Value, EdisError> {
    match file {
        Some(file) => client.kvm_upload(session, path, form, file).await,
        None => client.kvm_call(session, path, form).await,
    }
}

#[cfg(test)]
mod tests {
    use edisglobal_com_api::spec::find;

    use super::*;

    fn args(value: Value) -> JsonObject {
        match value {
            Value::Object(map) => map,
            _ => JsonObject::new(),
        }
    }

    fn policy(dir: &std::path::Path) -> FilePolicy {
        FilePolicy::new(&[dir.to_path_buf()])
            .unwrap()
            .with_base_dir(dir)
    }

    #[test]
    fn kvm_call_takes_kvm_id_and_form() {
        let dir = tempfile::tempdir().unwrap();
        let op = find("kvm_vnc_keyboard").unwrap();
        let prepared = build_call(
            op,
            &args(json!({"kvm_id": "kvm_1", "vnc_keyboard": "de"})),
            &policy(dir.path()),
        )
        .unwrap();
        assert_eq!(
            prepared,
            Prepared::Kvm {
                kvm_id: "kvm_1".into(),
                path: op.path.into(),
                form: vec![("vnc_keyboard".into(), "de".into())],
                file: None,
            }
        );
    }

    #[test]
    fn arguments_are_checked_before_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let files = policy(dir.path());
        let op = find("kvm_power_state").unwrap();
        let err = build_call(op, &args(json!({})), &files).unwrap_err();
        assert!(
            err.message().contains("missing required argument `kvm_id`"),
            "{err}"
        );
        let err = build_call(op, &args(json!({"kvm_id": "k", "x": 1})), &files).unwrap_err();
        assert!(err.message().contains("unknown argument `x`"), "{err}");
        assert!(err.message().contains("`jq`"), "{err}");

        let reinstall = find("kvm_reinstall").unwrap();
        let mut input = json!({"kvm_id": "k", "image": "debian", "password": "x"});
        let err = build_call(reinstall, &args(input.clone()), &files).unwrap_err();
        assert!(err.message().contains("requires `confirm: true`"), "{err}");
        input["confirm"] = json!(false);
        assert!(build_call(reinstall, &args(input), &files).is_err());
    }

    #[test]
    fn file_arguments_go_through_the_policy() {
        let dir = tempfile::tempdir().unwrap();
        let files = policy(dir.path());
        let op = find("kvm_replace_disk").unwrap();
        let disk = dir.path().join("disk.qcow2");
        std::fs::write(&disk, b"qcow").unwrap();
        let prepared = build_call(
            op,
            &args(json!({"kvm_id": "k", "file": "disk.qcow2", "pw": "x", "confirm": true})),
            &files,
        )
        .unwrap();
        match prepared {
            Prepared::Kvm { file, .. } => {
                assert_eq!(file.unwrap(), disk.canonicalize().unwrap());
            }
            other => panic!("{other:?}"),
        }
        let outside = tempfile::NamedTempFile::new().unwrap();
        let err = build_call(
            op,
            &args(json!({"kvm_id": "k", "file": outside.path(), "pw": "x", "confirm": true})),
            &files,
        )
        .unwrap_err();
        assert!(
            err.message().contains("outside the allowed directories"),
            "{err}"
        );
    }

    #[test]
    fn order_and_looking_glass_calls() {
        let dir = tempfile::tempdir().unwrap();
        let files = policy(dir.path());
        let services = find("order_services").unwrap();
        assert_eq!(
            build_call(services, &JsonObject::new(), &files).unwrap(),
            Prepared::Order {
                path: services.path.into(),
                json: true,
                multipart: false,
                params: Vec::new(),
            }
        );
        let ping = find("lg_ping").unwrap();
        match build_call(
            ping,
            &args(json!({"node": "at.edisglobal.com", "target": "example.com"})),
            &files,
        )
        .unwrap()
        {
            Prepared::LookingGlass {
                node,
                method,
                params,
                ..
            } => {
                assert_eq!(node.as_deref(), Some("at.edisglobal.com"));
                assert_eq!(method, LgMethod::Get);
                assert!(params.iter().all(|(name, _)| name != "node"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn values_become_strings() {
        assert_eq!(value_to_param(&json!("a")), "a");
        assert_eq!(value_to_param(&json!(5)), "5");
        assert_eq!(value_to_param(&json!(true)), "1");
        assert_eq!(value_to_param(&json!(false)), "0");
        assert_eq!(value_to_param(&json!(["1.2.3.4"])), r#"["1.2.3.4"]"#);
    }

    #[test]
    fn save_to_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let files = policy(dir.path());
        let mut input = args(json!({"save_to": "out.json", "kvm_id": "k"}));
        let path = take_save_to(&mut input, &files).unwrap().unwrap();
        assert!(path.ends_with("out.json"));
        assert!(!input.contains_key("save_to"));
        std::fs::write(dir.path().join("taken.json"), b"{}").unwrap();
        let mut input = args(json!({"save_to": "taken.json"}));
        let err = take_save_to(&mut input, &files).unwrap_err();
        assert!(err.message().contains("already exists"), "{err}");
        let mut input = args(json!({"save_to": 1}));
        assert!(take_save_to(&mut input, &files).is_err());
    }
}

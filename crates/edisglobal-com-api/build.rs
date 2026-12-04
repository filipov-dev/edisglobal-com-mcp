//! Сборка операций из снимка спецификации кабинета EDIS Global.
//!
//! Результат — `$OUT_DIR/operations.rs` со статическими таблицами: базовые адреса
//! сущностей, наборы инструментов и операции с готовой схемой аргументов (`input_schema`).
//! Их подключает `src/spec.rs`; во время работы сервер снимок не разбирает.
//!
//! Ошибки снимка ловятся здесь, до запуска сервера: некорректный JSON или
//! операция дополнения, ссылающаяся на функцию, которой нет в каталоге, или
//! на набор инструментов, которого нет в дополнении, ломают сборку.

use std::{env, fs, path::PathBuf};

const CATALOG_PATH: &str = "spec/catalog.json";
const OVERLAY_PATH: &str = "spec/overlay.json";

fn main() {
    println!("cargo:rerun-if-changed={CATALOG_PATH}");
    println!("cargo:rerun-if-changed={OVERLAY_PATH}");
    println!("cargo:rerun-if-changed=build.rs");

    let catalog_raw = read(CATALOG_PATH);
    let overlay_raw = read(OVERLAY_PATH);

    let catalog = parse(&catalog_raw, CATALOG_PATH);
    let overlay = parse(&overlay_raw, OVERLAY_PATH);

    validate_catalog(&catalog);
    validate_overlay(&overlay, &catalog);

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR не задан")).join("operations.rs");
    fs::write(&out, operations_rs(&catalog, &overlay))
        .expect("не удалось записать сгенерированные операции");
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("не удалось прочитать {path}: {error}"))
}

fn parse(raw: &str, path: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|error| panic!("{path}: некорректный JSON: {error}"))
}

fn as_array<'a>(
    value: &'a serde_json::Value,
    path: &str,
    field: &str,
) -> &'a Vec<serde_json::Value> {
    value
        .get(field)
        .and_then(|value| value.as_array())
        .unwrap_or_else(|| panic!("{path}: нет массива {field}"))
}

fn str_field<'a>(value: &'a serde_json::Value, path: &str, field: &str) -> &'a str {
    value
        .get(field)
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| panic!("{path}: нет строкового поля {field}"))
}

/// Проверка каталога: адреса сущностей, функции с уникальными именами, API, метод,
/// путь, флаг `json` и параметры с допустимыми локациями.
fn validate_catalog(catalog: &serde_json::Value) {
    let apis = catalog
        .get("apis")
        .and_then(|value| value.as_object())
        .unwrap_or_else(|| panic!("{CATALOG_PATH}: нет объекта apis с базовыми адресами"));
    if apis.is_empty() {
        panic!("{CATALOG_PATH}: объект apis пуст");
    }
    for (key, base) in apis {
        if !base.is_string() || base.as_str().unwrap().trim().is_empty() {
            panic!("{CATALOG_PATH}: apis.{key}: пустой или нестроковый адрес");
        }
    }

    let funcs = as_array(catalog, CATALOG_PATH, "funcs");
    let mut names = Vec::new();
    for func in funcs {
        let name = str_field(func, CATALOG_PATH, "name");
        if name.trim().is_empty() {
            panic!("{CATALOG_PATH}: функция без имени");
        }
        if names.contains(&name) {
            panic!("{CATALOG_PATH}: функция {name} встречается в каталоге дважды");
        }
        names.push(name);

        let api = str_field(func, CATALOG_PATH, "api");
        if !apis.contains_key(api) {
            panic!("{CATALOG_PATH}: функция {name}: api {api} не описан в apis");
        }

        let method = str_field(func, CATALOG_PATH, "method");
        if !matches!(method, "GET" | "POST" | "DELETE") {
            panic!("{CATALOG_PATH}: функция {name}: метод {method} вне GET|POST|DELETE");
        }

        let path = str_field(func, CATALOG_PATH, "path");
        if !path.starts_with('/') {
            panic!("{CATALOG_PATH}: функция {name}: путь {path} не начинается с /");
        }
        // Подстановки пути должны совпадать с параметрами location=path.
        let placeholders: Vec<&str> = path.split(['{', '}']).skip(1).step_by(2).collect();
        for placeholder in placeholders {
            if !func
                .get("params")
                .and_then(|params| params.as_array())
                .is_some_and(|params| {
                    params.iter().any(|param| {
                        param.get("name").and_then(|n| n.as_str()) == Some(placeholder)
                            && param.get("location").and_then(|l| l.as_str()) == Some("path")
                    })
                })
            {
                panic!(
                    "{CATALOG_PATH}: функция {name}: подстановка {{{placeholder}}} без параметра location=path"
                );
            }
        }

        if let Some(json) = func.get("json")
            && !json.is_boolean()
        {
            panic!("{CATALOG_PATH}: функция {name}: json должен быть булевым, получено {json}");
        }

        if let Some(multipart) = func.get("multipart")
            && !multipart.is_boolean()
        {
            panic!(
                "{CATALOG_PATH}: функция {name}: multipart должен быть булевым, получено {multipart}"
            );
        }

        let params = as_array(func, CATALOG_PATH, "params");
        for param in params {
            let param_name = str_field(param, CATALOG_PATH, "name");
            let location = str_field(param, CATALOG_PATH, "location");
            if !matches!(location, "query" | "form" | "path" | "body") {
                panic!(
                    "{CATALOG_PATH}: параметр {name}.{param_name}: location {location} вне query|form|path|body"
                );
            }
            if !param
                .get("required")
                .is_some_and(|value| value.is_boolean())
            {
                panic!("{CATALOG_PATH}: параметр {name}.{param_name}: нет булева required");
            }
            if let Some(kind) = param.get("type")
                && !matches!(kind.as_str(), Some("string" | "file"))
            {
                panic!("{CATALOG_PATH}: параметр {name}.{param_name}: type {kind} вне string|file");
            }
        }
    }
}

/// Проверка дополнения: наборы инструментов с уникальными slug и операции,
/// каждая из которых ссылается на функцию каталога и набор из дополнения.
fn validate_overlay(overlay: &serde_json::Value, catalog: &serde_json::Value) {
    let toolsets = as_array(overlay, OVERLAY_PATH, "toolsets");
    let mut slugs = Vec::new();
    for toolset in toolsets {
        let slug = str_field(toolset, OVERLAY_PATH, "slug");
        if slug.trim().is_empty() {
            panic!("{OVERLAY_PATH}: набор без slug");
        }
        if slugs.contains(&slug) {
            panic!("{OVERLAY_PATH}: набор {slug} встречается в дополнении дважды");
        }
        slugs.push(slug);
    }

    let func_names: Vec<&str> = as_array(catalog, CATALOG_PATH, "funcs")
        .iter()
        .map(|func| str_field(func, CATALOG_PATH, "name"))
        .collect();

    let operations = as_array(overlay, OVERLAY_PATH, "operations");
    for operation in operations {
        let func = str_field(operation, OVERLAY_PATH, "func");
        if !func_names.contains(&func) {
            panic!("{OVERLAY_PATH}: операция {func}: функции нет в каталоге");
        }

        let access = str_field(operation, OVERLAY_PATH, "access");
        if !matches!(access, "read" | "write" | "destructive" | "internal") {
            panic!(
                "{OVERLAY_PATH}: операция {func}: access {access} вне read|write|destructive|internal"
            );
        }

        let toolset = operation
            .get("toolset")
            .unwrap_or_else(|| panic!("{OVERLAY_PATH}: операция {func}: нет поля toolset"));
        match toolset {
            serde_json::Value::Null => {}
            serde_json::Value::String(slug) => {
                if !slugs.contains(&slug.as_str()) {
                    panic!("{OVERLAY_PATH}: операция {func}: набора {slug} нет в дополнении");
                }
            }
            other => panic!(
                "{OVERLAY_PATH}: операция {func}: toolset должен быть строкой или null, получено {other}"
            ),
        }

        let summary = str_field(operation, OVERLAY_PATH, "summary");
        if summary.trim().is_empty() {
            panic!("{OVERLAY_PATH}: операция {func}: пустое summary");
        }

        if let Some(confirm) = operation.get("confirm")
            && !confirm.is_boolean()
        {
            panic!(
                "{OVERLAY_PATH}: операция {func}: confirm должен быть булевым, получено {confirm}"
            );
        }
    }
}

/// Имя MCP-инструмента для функции снимка: точки и дефисы — подчёркивания
/// (`kvm.power-state` → `kvm_power_state`), как имена инструментов соседних серверов.
fn tool_name(func: &str) -> String {
    func.replace(['.', '-'], "_")
}

/// Прежнее имя инструмента (до перехода на mcp-kit 0.3): точка заменялась на дефис.
fn legacy_name(func: &str) -> String {
    func.replace('.', "-")
}

fn variant(value: &str, pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .find(|(key, _)| *key == value)
        .map(|(_, variant)| (*variant).to_owned())
        .unwrap_or_else(|| panic!("неизвестное значение {value}"))
}

/// Схема аргументов инструмента: параметры функции строками (файл — путь), плюс
/// обязательный `confirm` у операций с подтверждением. Фильтр `jq` добавляет реестр.
fn input_schema(func: &serde_json::Value, confirm: bool) -> String {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for param in as_array(func, CATALOG_PATH, "params") {
        let name = str_field(param, CATALOG_PATH, "name");
        let mut description = str_field(param, CATALOG_PATH, "description").to_owned();
        if param.get("type").and_then(|kind| kind.as_str()) == Some("file") {
            description.push_str(
                ". A path to a local file (absolute, or relative to the server's working \
                 directory) inside the directories allowed by the server",
            );
        }
        properties.insert(
            name.to_owned(),
            serde_json::json!({"type": "string", "description": description}),
        );
        if param.get("required").and_then(|value| value.as_bool()) == Some(true) {
            required.push(serde_json::Value::String(name.to_owned()));
        }
    }
    if confirm {
        properties.insert(
            "confirm".to_owned(),
            serde_json::json!({
                "type": "boolean",
                "description": "Set to true to confirm this irreversible operation. Without it \
                                nothing is sent."
            }),
        );
        required.push(serde_json::Value::String("confirm".to_owned()));
    }
    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
    .to_string()
}

/// Текст `$OUT_DIR/operations.rs`: статические таблицы базовых адресов, наборов и
/// операций. Внутренние операции (`internal`) в таблицу не попадают, путь auth — отдельная
/// константа для клиента.
fn operations_rs(catalog: &serde_json::Value, overlay: &serde_json::Value) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let apis = catalog
        .get("apis")
        .and_then(|value| value.as_object())
        .expect("apis проверены");
    let api_variants = [
        ("session", "Api::Session"),
        ("kvm", "Api::Kvm"),
        ("order", "Api::Order"),
        ("looking-glass", "Api::LookingGlass"),
    ];
    out.push_str("pub(crate) static BASES: &[(Api, &str)] = &[\n");
    for (key, base) in apis {
        let base = base.as_str().expect("адрес проверен");
        writeln!(out, "    ({}, {base:?}),", variant(key, &api_variants)).expect("строка");
    }
    out.push_str("];\n\n");

    out.push_str("pub(crate) static TOOLSETS: &[ToolsetDef] = &[\n");
    for toolset in as_array(overlay, OVERLAY_PATH, "toolsets") {
        writeln!(
            out,
            "    ToolsetDef {{ slug: {:?}, description: {:?} }},",
            str_field(toolset, OVERLAY_PATH, "slug"),
            str_field(toolset, OVERLAY_PATH, "description"),
        )
        .expect("строка");
    }
    out.push_str("];\n\n");

    let funcs = as_array(catalog, CATALOG_PATH, "funcs");
    let find = |name: &str| {
        funcs
            .iter()
            .find(|func| str_field(func, CATALOG_PATH, "name") == name)
            .expect("ссылка проверена")
    };
    let mut auth_path = None;
    let mut names = Vec::new();
    out.push_str("pub(crate) static OPERATIONS: &[OperationDef] = &[\n");
    for operation in as_array(overlay, OVERLAY_PATH, "operations") {
        let name = str_field(operation, OVERLAY_PATH, "func");
        let func = find(name);
        let access = str_field(operation, OVERLAY_PATH, "access");
        if access == "internal" {
            if name == "auth" {
                auth_path = Some(str_field(func, CATALOG_PATH, "path").to_owned());
            }
            continue;
        }
        let tool = tool_name(name);
        if names.contains(&tool) {
            panic!("{OVERLAY_PATH}: имя инструмента {tool} встречается дважды");
        }
        names.push(tool.clone());
        let toolset = operation
            .get("toolset")
            .and_then(|value| value.as_str())
            .unwrap_or_else(|| panic!("{OVERLAY_PATH}: у операции {name} нет набора"));
        let confirm = operation
            .get("confirm")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let flag = |field: &str| func.get(field).and_then(|value| value.as_bool()) == Some(true);
        let mut params = String::new();
        for param in as_array(func, CATALOG_PATH, "params") {
            let kind = match param.get("type").and_then(|kind| kind.as_str()) {
                Some("file") => "ParamKind::File",
                _ => "ParamKind::String",
            };
            let location = variant(
                str_field(param, CATALOG_PATH, "location"),
                &[
                    ("query", "ParamLocation::Query"),
                    ("form", "ParamLocation::Form"),
                    ("path", "ParamLocation::Path"),
                    ("body", "ParamLocation::Body"),
                ],
            );
            write!(
                params,
                "ParamDef {{ name: {:?}, location: {location}, required: {}, kind: {kind}, description: {:?} }}, ",
                str_field(param, CATALOG_PATH, "name"),
                param.get("required").and_then(|value| value.as_bool()) == Some(true),
                str_field(param, CATALOG_PATH, "description"),
            )
            .expect("строка");
        }
        writeln!(
            out,
            "    OperationDef {{ tool_name: {tool:?}, func: {name:?}, legacy_name: {legacy:?}, \
             api: {api}, method: {method}, path: {path:?}, params: &[{params}], json: {json}, \
             multipart: {multipart}, access: {access}, toolset: {toolset:?}, confirm: {confirm}, \
             summary: {summary:?}, description: {description:?}, input_schema: {schema:?} }},",
            legacy = legacy_name(name),
            api = variant(str_field(func, CATALOG_PATH, "api"), &api_variants),
            method = variant(
                str_field(func, CATALOG_PATH, "method"),
                &[
                    ("GET", "HttpMethod::Get"),
                    ("POST", "HttpMethod::Post"),
                    ("DELETE", "HttpMethod::Delete"),
                ],
            ),
            path = str_field(func, CATALOG_PATH, "path"),
            json = flag("json"),
            multipart = flag("multipart"),
            access = variant(
                access,
                &[
                    ("read", "AccessLevel::Read"),
                    ("write", "AccessLevel::Write"),
                    ("destructive", "AccessLevel::Destructive"),
                ],
            ),
            summary = str_field(operation, OVERLAY_PATH, "summary"),
            description = str_field(func, CATALOG_PATH, "description"),
            schema = input_schema(func, confirm),
        )
        .expect("строка");
    }
    out.push_str("];\n\n");
    let auth_path =
        auth_path.unwrap_or_else(|| panic!("{OVERLAY_PATH}: нет внутренней операции auth"));
    writeln!(out, "pub const AUTH_PATH: &str = {auth_path:?};").expect("строка");
    out
}

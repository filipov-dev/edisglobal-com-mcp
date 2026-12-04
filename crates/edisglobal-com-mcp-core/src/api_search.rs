//! Инструмент `api_search`: поиск по всем операциям кабинета EDIS Global.
//!
//! Ищет и по незарегистрированным операциям (выше `max_access` или вне включённых наборов),
//! чтобы агент мог узнать, что операция существует и что её включает, а не изобретал обходные
//! пути. Работает локально по таблице операций, в API не обращается.
//!
//! Оценка простая и предсказуемая: запрос делится на слова (всё, что не буква и не цифра, —
//! разделитель), у каждого слова есть варианты ([`variants`]), каждый вариант ищется
//! подстрокой без учёта регистра в полях операции с весами ([`score`]); слово получает вес
//! лучшего поля среди вариантов. Сначала идут операции, совпавшие по большему числу слов,
//! затем по сумме весов, затем с более коротким именем, затем по алфавиту.
//!
//! Описания операций — на английском, а агент и пользователь часто формулируют запрос
//! по-русски, поэтому варианты слова такие:
//!
//! - само слово (`ё` приводится к `е`);
//! - для русских слов — основа без окончания ([`russian_stem`]): «перезагрузка» →
//!   «перезагрузк»;
//! - английский перевод русской основы по словарю [`RU_EN`]: «перезагрузка» → `reset`
//!   находит `kvm_reset` и `kvm_soft_reset`;
//! - для английских слов — единственное число (`images` → `image`).

use std::sync::Arc;

use edisglobal_com_api::spec::{OperationDef, find, find_legacy, operations};
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::dynamic_toolsets::ENABLE_TOOLSET_TOOL;
use crate::error::ToolError;
use crate::registry::{SETTINGS_PLACE, ToolRegistry, access_hint, access_name, settings_change};
use crate::toolsets::available_toolsets;

/// Имя инструмента.
pub const API_SEARCH_TOOL: &str = "api_search";

/// Сколько результатов по умолчанию и максимум.
pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 100;

const ARGUMENTS: &[&str] = &["query", "tool_name", "toolset", "limit"];

/// Бонус за точное совпадение всего запроса с именем инструмента или функции.
const EXACT_BONUS: u32 = 100;

/// Минимальная длина русской основы: короче — слово ищется как есть («поле», «цель»).
const MIN_STEM_CHARS: usize = 4;

/// Окончания русских слов, самые длинные первыми. Это не морфология, а грубое отсечение,
/// которого хватает для поиска подстрокой.
const RUSSIAN_ENDINGS: &[&str] = &[
    "иями", "ями", "ами", "его", "ого", "ему", "ому", "ыми", "ими", "иях", "ах", "ях", "ов", "ев",
    "ей", "ой", "ий", "ый", "ая", "яя", "ое", "ее", "ые", "ие", "ую", "юю", "ом", "ем", "ам", "ям",
    "а", "я", "о", "е", "ы", "и", "у", "ю", "ь", "й",
];

/// Перевод основ русских слов в слова, которые встречаются в путях и именах операций.
/// Ключ сравнивается с началом основы (или слова) запроса.
const RU_EN: &[(&str, &[&str])] = &[
    ("питани", &["power"]),
    ("включ", &["power_on", "enable"]),
    ("выключ", &["power_off", "disable"]),
    ("перезагруз", &["reset"]),
    ("перезапуск", &["reset"]),
    ("ребут", &["reset"]),
    ("состояни", &["state", "status"]),
    ("статус", &["status", "state"]),
    ("образ", &["image", "iso"]),
    ("переустанов", &["reinstall"]),
    ("установ", &["install", "reinstall"]),
    ("смонтир", &["mount"]),
    ("монтир", &["mount"]),
    ("отмонтир", &["unmount"]),
    ("диск", &["disk", "qcow2"]),
    ("скриншот", &["screenshot"]),
    ("снимок", &["screenshot"]),
    ("экран", &["screenshot"]),
    ("конфиг", &["config"]),
    ("настройк", &["config", "settings"]),
    ("процессор", &["cpu"]),
    ("нагрузк", &["cpu", "usage"]),
    ("трафик", &["traffic"]),
    ("пул", &["pool"]),
    ("пополнен", &["refill", "autohydration"]),
    ("гидрат", &["autohydration", "hydration"]),
    ("консол", &["vnc", "screenshot"]),
    ("клавиатур", &["keyboard"]),
    ("пароль", &["password", "vnc"]),
    ("обратн", &["ptr", "rdns"]),
    ("днс", &["ptr", "dns"]),
    ("хук", &["hooks", "webhook"]),
    ("вебхук", &["hooks", "webhook"]),
    ("уведомлен", &["hooks"]),
    ("заказ", &["order"]),
    ("услуг", &["services", "service"]),
    ("сервер", &["kvm", "services"]),
    ("впс", &["kvm"]),
    ("тариф", &["products"]),
    ("продукт", &["products"]),
    ("локаци", &["locations", "location"]),
    ("баланс", &["balance"]),
    ("оплат", &["paymentmethods", "billingcycles"]),
    ("платеж", &["paymentmethods"]),
    ("период", &["billingcycles"]),
    ("апгрейд", &["upgrade"]),
    ("улучш", &["upgrade"]),
    ("отмен", &["cancel"]),
    ("адрес", &["ip"]),
    ("пинг", &["ping"]),
    ("порт", &["port"]),
    ("трассир", &["traceroute", "probes", "mtr"]),
    ("маршрут", &["traceroute", "probes"]),
    ("сет", &["looking-glass", "lg"]),
];

/// Описание инструмента.
pub fn api_search_tool() -> Tool {
    let schema = json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Words to search for in operation names, summaries, descriptions, \
                    paths and toolsets, in English or Russian, e.g. `reinstall`, `power state`, \
                    `перезагрузка` or `/kvm/v2/get/power`."
            },
            "tool_name": {
                "type": "string",
                "description": "Exact tool name of one operation (from a previous search) to get \
                    its full input schema instead of searching. Mutually exclusive with `query`."
            },
            "toolset": {
                "type": "string",
                "description": "Limit the search to one toolset (e.g. `power`). Without `query`, \
                    lists all operations of the toolset."
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_LIMIT,
                "description": format!("Maximum number of results (default {DEFAULT_LIMIT}, max {MAX_LIMIT}).")
            }
        },
        "additionalProperties": false
    });
    let schema = match schema {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    };
    let description = "Search all EDIS Global API operations (Management API, Order API, \
        Looking Glass), including those whose tools are not enabled on this server. Each result \
        shows the tool name, API, HTTP method and path, access level, toolset, required \
        arguments, whether the tool is registered here and, if not, what enables it \
        (`enable_with`). Pass `tool_name` to get the full input schema of one operation.\n\n\
        If the tool is registered, call it directly. If only its toolset is disabled, enable it \
        with `enable_toolset` when the server offers that tool, or call the same API and path \
        with `api_request`, or ask the user to enable the toolset. If it needs a higher \
        access level, ask the user to allow it as `enable_with` and `note` say. Registered tools \
        and `api_request` accept an optional `jq` filter to shrink the response.\n\n\
        Access: read-only (does not call the API).";
    let mut tool = Tool::new(API_SEARCH_TOOL, description, Arc::new(schema));
    tool.title = Some("Search EDIS API operations".to_owned());
    tool.annotations = Some(
        ToolAnnotations::with_title("Search EDIS API operations")
            .read_only(true)
            .open_world(false),
    );
    tool
}

/// Выполняет поиск; результат — компактный JSON.
pub fn search(args: &JsonObject, registry: &ToolRegistry) -> Result<String, ToolError> {
    reject_unknown(args)?;
    let query = optional_string(args, "query")?.unwrap_or_default();
    let tool_name = optional_string(args, "tool_name")?;
    let toolset = optional_string(args, "toolset")?.filter(|slug| !slug.is_empty());
    let limit = parse_limit(args.get("limit"))?;

    if let Some(name) = tool_name.filter(|name| !name.is_empty()) {
        if !query.is_empty() {
            return Err(ToolError::new(
                "`query` and `tool_name` are mutually exclusive; pass `tool_name` to inspect one \
                 operation or `query` to search",
            ));
        }
        return describe(name, registry);
    }

    if let Some(slug) = toolset
        && !available_toolsets().iter().any(|t| t.slug == slug)
    {
        let list: Vec<&str> = available_toolsets().iter().map(|t| t.slug).collect();
        return Err(ToolError::new(format!(
            "unknown toolset `{slug}`; available toolsets: {}",
            list.join(", ")
        )));
    }
    if query.is_empty() && toolset.is_none() {
        return Err(ToolError::new(
            "pass `query` (words to search for), `toolset`, or `tool_name`",
        ));
    }

    let hits = rank(query, toolset);
    let total = hits.len();
    let results: Vec<Value> = hits
        .into_iter()
        .take(limit)
        .map(|(op, _)| summary_entry(op, registry))
        .collect();
    let mut out = Map::new();
    out.insert("total_matches".into(), json!(total));
    out.insert("returned".into(), json!(results.len()));
    out.insert("results".into(), Value::Array(results));
    if total > limit {
        out.insert(
            "note".into(),
            json!("More operations match: refine the query, filter by `toolset` or raise `limit`."),
        );
    } else if total == 0 {
        out.insert(
            "note".into(),
            json!("Nothing matches: try other words (English API names such as `power`, `reinstall`, `order` work best) or list a toolset with `toolset`."),
        );
    }
    Ok(Value::Object(out).to_string())
}

/// Операции, отсортированные по релевантности, с оценкой.
pub fn rank(query: &str, toolset: Option<&str>) -> Vec<(&'static OperationDef, u32)> {
    let tokens = tokenize(query);
    let whole = normalize(query.trim());
    let mut hits: Vec<(&'static OperationDef, usize, u32)> = operations()
        .iter()
        .filter(|op| toolset.is_none_or(|slug| op.toolset == slug))
        .filter_map(|op| {
            if tokens.is_empty() {
                return Some((op, 0, 0));
            }
            let (matched, mut score) = score(op, &tokens);
            if matched == 0 {
                return None;
            }
            if whole == op.tool_name || whole == op.func || whole == op.legacy_name {
                score += EXACT_BONUS;
            }
            Some((op, matched, score))
        })
        .collect();
    hits.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            // При равной оценке короче имя — меньше посторонних слов. Без запроса (только
            // набор) список идёт по алфавиту.
            .then_with(|| {
                if tokens.is_empty() {
                    std::cmp::Ordering::Equal
                } else {
                    a.0.tool_name.len().cmp(&b.0.tool_name.len())
                }
            })
            .then_with(|| a.0.tool_name.cmp(b.0.tool_name))
    });
    hits.into_iter().map(|(op, _, score)| (op, score)).collect()
}

/// Нижний регистр и `ё` → `е`.
fn normalize(text: &str) -> String {
    text.to_lowercase().replace('ё', "е")
}

/// Слова запроса без повторов, у каждого — список вариантов (см. описание модуля).
fn tokenize(query: &str) -> Vec<Vec<String>> {
    let mut words: Vec<String> = Vec::new();
    for word in query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let word = normalize(word);
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words.iter().map(|word| variants(word)).collect()
}

/// Варианты одного слова: само слово, русская основа и её перевод, английское единственное
/// число.
fn variants(word: &str) -> Vec<String> {
    let mut out = vec![word.to_owned()];
    let mut push = |value: &str| {
        if !value.is_empty() && !out.iter().any(|known| known == value) {
            out.push(value.to_owned());
        }
    };
    if word.chars().any(is_cyrillic) {
        let stem = russian_stem(word);
        push(&stem);
        for (key, translations) in RU_EN {
            if word.starts_with(key) || stem.starts_with(key) {
                for translation in *translations {
                    push(translation);
                }
            }
        }
    } else if word.len() > 3 {
        if let Some(stem) = word.strip_suffix("ies") {
            push(&format!("{stem}y"));
        } else if let Some(singular) = word.strip_suffix('s') {
            push(singular);
        }
    }
    out
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё')
}

/// Основа русского слова: без самого длинного подходящего окончания, если остаётся не меньше
/// [`MIN_STEM_CHARS`] букв.
fn russian_stem(word: &str) -> String {
    let length = word.chars().count();
    for ending in RUSSIAN_ENDINGS {
        if let Some(stem) = word.strip_suffix(ending)
            && length - ending.chars().count() >= MIN_STEM_CHARS
        {
            return stem.to_owned();
        }
    }
    word.to_owned()
}

/// Сколько слов совпало и сумма весов лучших полей.
fn score(op: &OperationDef, tokens: &[Vec<String>]) -> (usize, u32) {
    let fields: [(u32, String); 6] = [
        (6, op.tool_name.to_lowercase()),
        (4, op.func.to_lowercase()),
        (3, format!("{} {}", op.api.as_str(), op.path.to_lowercase())),
        (3, toolset_text(op)),
        (2, normalize(op.summary)),
        (
            1,
            format!("{} {}", normalize(op.description), op.method.as_str()).to_lowercase(),
        ),
    ];
    let mut matched = 0;
    let mut total = 0;
    for variants in tokens {
        let best = variants
            .iter()
            .flat_map(|needle| {
                fields
                    .iter()
                    .map(move |(weight, text)| field_score(text, needle, *weight))
            })
            .max()
            .unwrap_or(0);
        if best > 0 {
            matched += 1;
            total += best;
        }
    }
    (matched, total)
}

/// Вес совпадения слова с полем: начало слова поля (`reset` в `kvm_soft_reset`) — двойной
/// вес, середина слова (`set` в `reset`) — одинарный, нет совпадения — 0.
fn field_score(text: &str, needle: &str, weight: u32) -> u32 {
    let mut best = 0;
    for (index, _) in text.match_indices(needle) {
        let word_start = text[..index]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        if word_start {
            return weight * 2;
        }
        best = weight;
    }
    best
}

/// Slug и описание набора.
fn toolset_text(op: &OperationDef) -> String {
    let description = available_toolsets()
        .into_iter()
        .find(|t| t.slug == op.toolset)
        .map(|t| t.description)
        .unwrap_or_default();
    normalize(&format!("{} {description}", op.toolset))
}

/// Краткая запись операции для результатов поиска.
fn summary_entry(op: &'static OperationDef, registry: &ToolRegistry) -> Value {
    let mut entry = Map::new();
    entry.insert("tool_name".into(), json!(op.tool_name));
    entry.insert("api".into(), json!(op.api.as_str()));
    entry.insert("method".into(), json!(op.method.as_str()));
    entry.insert("path".into(), json!(op.path));
    entry.insert("summary".into(), json!(op.summary.trim()));
    entry.insert("access".into(), json!(access_name(op.access)));
    entry.insert("toolset".into(), json!(op.toolset));
    entry.insert("required_params".into(), json!(required_params(op)));
    if op.confirm {
        entry.insert("requires_confirm".into(), json!(true));
    }
    insert_availability(&mut entry, op, registry);
    Value::Object(entry)
}

/// Полное описание одной операции со схемой аргументов.
fn describe(name: &str, registry: &ToolRegistry) -> Result<String, ToolError> {
    let Some(op) = find(name).or_else(|| find_legacy(name)) else {
        let similar: Vec<&str> = rank(name, None)
            .into_iter()
            .take(5)
            .map(|(op, _)| op.tool_name)
            .collect();
        let hint = if similar.is_empty() {
            "use `query` to search".to_owned()
        } else {
            format!("similar: {}", similar.join(", "))
        };
        return Err(ToolError::new(format!(
            "unknown operation `{name}`; {hint}"
        )));
    };
    let schema: Value = serde_json::from_str(op.input_schema).unwrap_or(Value::Null);
    let mut entry = Map::new();
    entry.insert("tool_name".into(), json!(op.tool_name));
    entry.insert("api".into(), json!(op.api.as_str()));
    entry.insert("method".into(), json!(op.method.as_str()));
    entry.insert("path".into(), json!(op.path));
    entry.insert("summary".into(), json!(op.summary.trim()));
    entry.insert("description".into(), json!(op.description.trim()));
    entry.insert("access".into(), json!(access_name(op.access)));
    entry.insert("toolset".into(), json!(op.toolset));
    if op.confirm {
        entry.insert("requires_confirm".into(), json!(true));
    }
    if op.tool_name != name {
        entry.insert(
            "note_renamed".into(),
            json!(format!("`{name}` is the old name of `{}`", op.tool_name)),
        );
    }
    insert_availability(&mut entry, op, registry);
    entry.insert("input_schema".into(), schema);
    Ok(Value::Object(entry).to_string())
}

/// `registered`, а для незарегистрированных — что их включает (`enable_with`) и что делать
/// (`note`). Настройки сервера — в профиле (`edisglobal-com-mcp ui`).
fn insert_availability(entry: &mut Map<String, Value>, op: &OperationDef, registry: &ToolRegistry) {
    let registered = registry.get(op.tool_name).is_some();
    entry.insert("registered".into(), json!(registered));
    if registered {
        return;
    }
    let mut needs = Vec::new();
    let access_ok = registry.max_access().allows(op.access);
    if !access_ok {
        needs.push(format!("`{}` access", access_name(op.access)));
    }
    if registry.is_dynamic() {
        // Набор агент включает сам; пользователь нужен только для уровня доступа.
        if access_ok {
            entry.insert(
                "enable_with".into(),
                json!(format!(
                    "{ENABLE_TOOLSET_TOOL} {{\"toolset\": \"{}\"}}",
                    op.toolset
                )),
            );
            entry.insert(
                "note".into(),
                json!(format!(
                    "Its toolset is not enabled: call `{ENABLE_TOOLSET_TOOL}` with this toolset, \
                     or call the same API and path with `api_request`."
                )),
            );
            return;
        }
    } else if !registry.toolset_enabled(op.toolset) {
        needs.push(format!("toolset `{}`", op.toolset));
    }
    entry.insert(
        "enable_with".into(),
        json!(format!("{} {SETTINGS_PLACE}", needs.join(" and "))),
    );
    let note = if access_ok {
        format!(
            "Its toolset is not enabled: call the same API and path with `api_request`, or \
             ask the user to enable the toolset {}.",
            settings_change()
        )
    } else {
        format!(
            "Needs a higher access level than this server allows: if the change is intended, \
             ask the user to {}.",
            access_hint(op.access)
        )
    };
    entry.insert("note".into(), json!(note));
}

/// Имена обязательных параметров операции.
fn required_params(op: &OperationDef) -> Vec<&'static str> {
    op.params
        .iter()
        .filter(|param| param.required)
        .map(|param| param.name)
        .collect()
}

fn reject_unknown(args: &JsonObject) -> Result<(), ToolError> {
    let unknown: Vec<String> = args
        .keys()
        .filter(|key| !ARGUMENTS.contains(&key.as_str()))
        .map(|key| format!("`{key}`"))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(ToolError::new(format!(
        "unknown argument(s) {}; allowed arguments: `query`, `tool_name`, `toolset`, `limit`",
        unknown.join(", ")
    )))
}

fn optional_string<'a>(args: &'a JsonObject, name: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim())),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a string"
        ))),
    }
}

fn parse_limit(value: Option<&Value>) -> Result<usize, ToolError> {
    let limit = match value {
        None | Some(Value::Null) => return Ok(DEFAULT_LIMIT),
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
        Some(_) => None,
    };
    match limit {
        Some(0) | None => Err(ToolError::new(format!(
            "argument `limit` must be a positive integer (max {MAX_LIMIT})"
        ))),
        Some(n) => Ok(usize::try_from(n).unwrap_or(MAX_LIMIT).min(MAX_LIMIT)),
    }
}

#[cfg(test)]
mod tests {
    use edisglobal_com_api::spec::AccessLevel;

    use super::*;
    use crate::ServerOptions;

    fn registry(max_access: AccessLevel, toolsets: Option<&[&str]>) -> ToolRegistry {
        ToolRegistry::new(&ServerOptions {
            max_access,
            toolsets: toolsets.map(|t| t.iter().map(|s| (*s).to_owned()).collect()),
            ..ServerOptions::default()
        })
        .unwrap()
    }

    fn args(value: Value) -> JsonObject {
        match value {
            Value::Object(map) => map,
            _ => JsonObject::new(),
        }
    }

    fn top(query: &str) -> Vec<&'static str> {
        rank(query, None)
            .into_iter()
            .take(3)
            .map(|(op, _)| op.tool_name)
            .collect()
    }

    #[test]
    fn finds_operations_in_english_and_russian() {
        assert_eq!(top("power state")[0], "kvm_power_state");
        assert_eq!(top("reinstall")[0], "kvm_reinstall");
        assert!(
            top("баланс").contains(&"order_balance"),
            "{:?}",
            top("баланс")
        );
        assert!(top("пинг").contains(&"lg_ping"), "{:?}", top("пинг"));
        assert!(
            top("переустановка").contains(&"kvm_reinstall"),
            "{:?}",
            top("переустановка")
        );
        assert!(top("/kvm/v2/get/power").contains(&"kvm_power_state"));
        // Старое имя находится точно.
        assert_eq!(top("kvm-power-state")[0], "kvm_power_state");
    }

    #[test]
    fn results_tell_what_enables_a_tool() {
        let registry = registry(AccessLevel::Read, Some(&["power"]));
        let out: Value =
            serde_json::from_str(&search(&args(json!({"query": "reinstall"})), &registry).unwrap())
                .unwrap();
        let first = &out["results"][0];
        assert_eq!(first["tool_name"], "kvm_reinstall");
        assert_eq!(first["access"], "destructive");
        assert_eq!(first["requires_confirm"], true);
        assert_eq!(first["registered"], false);
        assert!(
            first["enable_with"]
                .as_str()
                .unwrap()
                .contains("destructive"),
            "{first}"
        );

        let out: Value = serde_json::from_str(
            &search(&args(json!({"toolset": "power", "limit": 50})), &registry).unwrap(),
        )
        .unwrap();
        assert_eq!(out["total_matches"], 5);
        assert!(
            out["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["tool_name"] == "kvm_power_state" && r["registered"] == true)
        );
    }

    #[test]
    fn describes_one_operation_by_new_or_old_name() {
        let registry = registry(AccessLevel::Read, None);
        let out: Value = serde_json::from_str(
            &search(&args(json!({"tool_name": "lg-ping"})), &registry).unwrap(),
        )
        .unwrap();
        assert_eq!(out["tool_name"], "lg_ping");
        assert!(out["note_renamed"].as_str().unwrap().contains("lg-ping"));
        assert!(
            out["input_schema"]["properties"]["target"].is_object(),
            "{out}"
        );

        let err = search(&args(json!({"tool_name": "kvm_powr_state"})), &registry).unwrap_err();
        assert!(err.to_string().contains("unknown operation"), "{err}");
    }

    #[test]
    fn rejects_bad_arguments() {
        let registry = registry(AccessLevel::Read, None);
        for bad in [
            json!({}),
            json!({"query": "x", "tool_name": "lg_ping"}),
            json!({"toolset": "nope"}),
            json!({"query": "x", "limit": 0}),
            json!({"query": "x", "other": 1}),
        ] {
            assert!(search(&args(bad.clone()), &registry).is_err(), "{bad}");
        }
    }
}

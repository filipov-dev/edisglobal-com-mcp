//! Вырезание значений, похожих на учётные данные, из ответов кабинета.
//!
//! В кабинете EDIS учётные данные встречаются в ответах, которые отражают аргументы
//! запроса: пароль кабинета (`pw`), подпись сессии (`signature`), root-пароль
//! переустановки (`password`, `pw`), пароль VNC (`vnc_pw`) и пароль обратного вызова
//! webhooks (`callback_pw`). Агенту эти значения не нужны, а в его контексте они опасны:
//! оттуда они легко попадают в логи, коммиты и документацию. Поэтому во всех ответах —
//! успешных и ошибках — значения заменяются на [`REDACTED`], а к результату добавляется
//! пометка ([`Redactions::note`]).
//!
//! Правила:
//!
//! 1. **Поля по имени** ([`is_credential_key`]): строковое значение поля, имя которого похоже
//!    на пароль, токен, ключ или подпись ([`CREDENTIAL_KEYS`]), на любой глубине.
//!    Исключения: признаки (`has_password`, `is_secret`) и пустые строки.
//! 2. **Значения по форме** ([`redact_secret_values`]) в любой строке: значения `Bearer …` и
//!    `Basic …`, JWT, блоки закрытых ключей PEM и пароли в URL (`https://user:пароль@host`).
//!    Заменяется только сам секрет, остальной текст остаётся.
//!
//! Для текстов ошибок правило 1 применяется к парам `"ключ": "строка"` в тексте, правило 2 —
//! ко всему тексту ([`redact_message`]).
//!
//! Известные секреты профиля (пароль кабинета, подписи сессий) клиент EDIS вырезает сам
//! (`EdisClient::scrub`) — эти правила работают поверх.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::Value;

/// Чем заменяются скрытые значения (то же, что `edisglobal_com_api::SCRUBBED`).
pub const REDACTED: &str = edisglobal_com_api::SCRUBBED;

/// Имена полей с учётными данными. Совпадение — имя целиком или суффикс после `_`
/// (`vnc_pw`, `callback_pw`, `root_password`) без учёта регистра; camelCase, `-`, `.` и
/// пробелы приводятся к `_`.
pub const CREDENTIAL_KEYS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "pw",
    "passphrase",
    "secret",
    "token",
    "access_token",
    "refresh_token",
    "private_key",
    "privatekey",
    "api_key",
    "apikey",
    "client_secret",
    "credentials",
    "authorization",
    "cookie",
    "signature",
];

/// Префиксы флагов (`has_password`, `is_secret`): это признаки, а не значения.
const FLAG_PREFIXES: &[&str] = &["has_", "is_"];

/// Что было скрыто в одном ответе.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Redactions {
    /// Имена полей, значения которых скрыты целиком (правило 1).
    pub credential_fields: BTreeSet<String>,
    /// Сколько значений, похожих на секреты по форме, скрыто внутри строк (правило 2).
    pub secret_values: usize,
}

impl Redactions {
    pub fn is_empty(&self) -> bool {
        self.credential_fields.is_empty() && self.secret_values == 0
    }

    /// Пояснение для агента; `None`, если ничего не скрыто.
    pub fn note(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        if !self.credential_fields.is_empty() {
            let fields: Vec<&str> = self.credential_fields.iter().map(String::as_str).collect();
            parts.push(format!(
                "Values of fields that look like credentials were replaced with \"{REDACTED}\": \
                 {}.",
                fields.join(", ")
            ));
        }
        if self.secret_values > 0 {
            parts.push(format!(
                "{} value(s) that look like tokens, private keys or passwords (Authorization \
                 values, JWTs, passwords in URLs) were replaced with \"{REDACTED}\" inside the \
                 text.",
                self.secret_values
            ));
        }
        Some(format!(
            "[{} The server never shows them; do not ask the user for them, and do not try to \
             recover them in other ways.]",
            parts.join(" ")
        ))
    }
}

/// Похоже ли имя поля на поле с учётными данными (см. [`CREDENTIAL_KEYS`]).
pub fn is_credential_key(key: &str) -> bool {
    let key = normalize_key(key);
    if FLAG_PREFIXES.iter().any(|prefix| key.starts_with(prefix)) {
        return false;
    }
    CREDENTIAL_KEYS.iter().any(|candidate| {
        key == *candidate
            || key
                .strip_suffix(candidate)
                .is_some_and(|rest| rest.ends_with('_'))
    })
}

/// `accessToken`, `Access-Token` → `access_token`.
fn normalize_key(key: &str) -> String {
    let mut normalized = String::with_capacity(key.len() + 4);
    let mut previous: Option<char> = None;
    for c in key.trim().chars() {
        if c.is_uppercase() && previous.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit()) {
            normalized.push('_');
        }
        if matches!(c, '-' | ' ' | '.') {
            normalized.push('_');
        } else {
            normalized.extend(c.to_lowercase());
        }
        previous = Some(c);
    }
    normalized
}

/// Вырезает значения из JSON-ответа.
pub fn redact_json(json: &mut Value) -> Redactions {
    let mut redactions = Redactions::default();
    walk(json, &mut redactions);
    redactions
}

fn walk(value: &mut Value, redactions: &mut Redactions) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                match item {
                    Value::String(text) if !text.is_empty() && is_credential_key(key) => {
                        if text != REDACTED {
                            *text = REDACTED.to_owned();
                            redactions.credential_fields.insert(key.clone());
                        }
                    }
                    // Числовой пароль тоже пароль.
                    Value::Number(_) if is_credential_key(key) => {
                        *item = Value::String(REDACTED.to_owned());
                        redactions.credential_fields.insert(key.clone());
                    }
                    _ => walk(item, redactions),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| walk(item, redactions)),
        Value::String(text) => {
            redactions.secret_values += redact_secret_values_in_place(text);
        }
        _ => {}
    }
}

struct SecretPattern {
    regex: Regex,
    /// Группа с секретом; остальной текст совпадения сохраняется.
    group: usize,
    /// Дополнительная проверка секрета: отсекает похожие обычные слова.
    accept: fn(&str) -> bool,
}

fn any_value(_: &str) -> bool {
    true
}

/// Значение после `Bearer`: токены содержат цифры, обычные слова — нет.
fn has_digit(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_digit())
}

/// Значение после `Basic`: base64 (длина кратна 4) с цифрой или выравниванием `=`.
fn looks_like_base64(value: &str) -> bool {
    value.len().is_multiple_of(4) && (value.ends_with('=') || has_digit(value))
}

static SECRET_PATTERNS: LazyLock<Vec<SecretPattern>> = LazyLock::new(|| {
    let pattern = |source: &str, group: usize, accept: fn(&str) -> bool| {
        Regex::new(source).ok().map(|regex| SecretPattern {
            regex,
            group,
            accept,
        })
    };
    [
        // Блок закрытого ключа PEM (до конца блока или до конца текста, если он обрезан).
        pattern(
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?s:.*?)(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)",
            0,
            any_value,
        ),
        // Значение заголовка авторизации: схема остаётся, токен скрывается.
        pattern(
            r"\bBearer\s+([A-Za-z0-9._~+/=-][A-Za-z0-9._~+/=_-]{15,})",
            1,
            has_digit,
        ),
        pattern(r"\bBasic\s+([A-Za-z0-9+/]{8,}={0,2})", 1, looks_like_base64),
        // JWT.
        pattern(
            r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
            0,
            any_value,
        ),
        // Пароль в URL: `scheme://user:пароль@host`.
        pattern(
            r#"\b[A-Za-z][A-Za-z0-9+.-]*://[^\s/:@"'<>]+:([^\s/@"'<>]+)@"#,
            1,
            any_value,
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
});

/// Заменяет в тексте значения, похожие на секреты по форме (правило 2). Возвращает текст
/// и число замен.
pub fn redact_secret_values(text: &str) -> (String, usize) {
    let mut current = text.to_owned();
    let count = redact_secret_values_in_place(&mut current);
    (current, count)
}

fn redact_secret_values_in_place(text: &mut String) -> usize {
    // Быстрый выход для обычных строк: у всех шаблонов есть одна из этих подстрок.
    const MARKERS: &[&str] = &["PRIVATE KEY", "Bearer", "Basic", "eyJ", "://"];
    if !MARKERS.iter().any(|marker| text.contains(marker)) {
        return 0;
    }
    let mut count = 0;
    for pattern in SECRET_PATTERNS.iter() {
        let replaced = pattern.regex.replace_all(text, |caps: &Captures<'_>| {
            let whole = caps.get(0).map_or("", |m| m.as_str());
            let Some(secret) = caps.get(pattern.group) else {
                return whole.to_owned();
            };
            if secret.as_str() == REDACTED || !(pattern.accept)(secret.as_str()) {
                return whole.to_owned();
            }
            count += 1;
            let start = secret.start() - caps.get(0).map_or(0, |m| m.start());
            let end = start + secret.len();
            format!("{}{REDACTED}{}", &whole[..start], &whole[end..])
        });
        if let std::borrow::Cow::Owned(updated) = replaced {
            *text = updated;
        }
    }
    count
}

/// Вырезает значения из текста: строковые значения пар `"ключ": "строка"` с ключами
/// учётных данных, в том числе незакрытая строка в конце (обрезанное тело), и значения,
/// похожие на секреты по форме.
pub fn redact_text(text: &str) -> (String, Redactions) {
    let mut redactions = Redactions::default();
    let mut text = redact_credential_pairs(text, &mut redactions);
    redactions.secret_values += redact_secret_values_in_place(&mut text);
    (text, redactions)
}

fn redact_credential_pairs(text: &str, redactions: &mut Redactions) -> String {
    let bytes = text.as_bytes();
    let skip_ws = |mut i: usize| {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    };
    let mut result = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while let Some(offset) = text.get(i..).and_then(|rest| rest.find('"')) {
        let start = i + offset;
        let (key_end, after_key) = string_end(bytes, start);
        i = after_key;
        let colon = skip_ws(after_key);
        if bytes.get(colon) != Some(&b':') {
            continue;
        }
        let value_start = skip_ws(colon + 1);
        if bytes.get(value_start) != Some(&b'"') {
            continue;
        }
        let (value_end, after_value) = string_end(bytes, value_start);
        i = after_value;
        let key = text.get(start + 1..key_end).unwrap_or_default();
        let value = text.get(value_start + 1..value_end).unwrap_or_default();
        if !value.is_empty() && value != REDACTED && is_credential_key(key) {
            result.push_str(text.get(copied..value_start).unwrap_or_default());
            result.push('"');
            result.push_str(REDACTED);
            result.push('"');
            copied = after_value;
            redactions.credential_fields.insert(key.to_owned());
        }
    }
    result.push_str(text.get(copied..).unwrap_or_default());
    result
}

/// Для строки, открытой кавычкой в `start`: позиция закрывающей кавычки (или конец текста)
/// и позиция сразу после строки. Обе позиции — границы символов UTF-8: это `"` или конец.
fn string_end(bytes: &[u8], start: usize) -> (usize, usize) {
    let mut j = start + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'"' => return (j, j + 1),
            _ => j += 1,
        }
    }
    (bytes.len(), bytes.len())
}

/// Текст сообщения для агента (ошибки): значения по форме и пары `"ключ": "строка"`.
/// Возвращает текст с пометкой, если что-то скрыто.
pub fn redact_message(text: &str) -> String {
    let (mut text, redactions) = redact_text(text);
    if let Some(note) = redactions.note() {
        text.push_str("\n\n");
        text.push_str(&note);
    }
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn credential_keys() {
        for key in [
            "pw",
            "vnc_pw",
            "callback_pw",
            "password",
            "rootPassword",
            "signature",
            "api-key",
            "Authorization",
        ] {
            assert!(is_credential_key(key), "{key}");
        }
        for key in [
            "kvm_id",
            "has_password",
            "is_secret",
            "power",
            "pwr",
            "api_host",
            "valid_until",
            "email",
        ] {
            assert!(!is_credential_key(key), "{key}");
        }
    }

    #[test]
    fn json_fields_and_values_are_redacted() {
        let mut value = json!({
            "data": {
                "vnc_pw": "s3cret-vnc",
                "password": 123456,
                "signature": "",
                "status": "ok",
                "nested": [{"callback_pw": "x"}],
                "log": "fetch https://user:hunter2@example.com/file and Bearer abcdef0123456789xyz"
            }
        });
        let redactions = redact_json(&mut value);
        assert_eq!(value["data"]["vnc_pw"], REDACTED);
        assert_eq!(value["data"]["password"], REDACTED);
        assert_eq!(value["data"]["signature"], "");
        assert_eq!(value["data"]["status"], "ok");
        assert_eq!(value["data"]["nested"][0]["callback_pw"], REDACTED);
        let log = value["data"]["log"].as_str().unwrap();
        assert!(
            !log.contains("hunter2") && !log.contains("abcdef0123456789xyz"),
            "{log}"
        );
        assert!(log.contains("https://user:[redacted]@example.com"), "{log}");
        assert_eq!(redactions.secret_values, 2);
        assert_eq!(
            redactions.credential_fields.iter().collect::<Vec<_>>(),
            ["callback_pw", "password", "vnc_pw"]
        );
        let note = redactions.note().unwrap();
        assert!(
            note.contains("vnc_pw") && note.contains("never shows"),
            "{note}"
        );

        // Повторный проход ничего не находит.
        assert!(redact_json(&mut value).is_empty());
        assert!(Redactions::default().note().is_none());
    }

    #[test]
    fn messages_are_redacted() {
        let text =
            redact_message(r#"EDIS Global returned HTTP 400: {"error":"bad","pw":"hunter2","sig"#);
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("\"pw\":\"[redacted]\""), "{text}");
        assert!(text.contains("never shows"), "{text}");
        let clean = redact_message("plain error");
        assert_eq!(clean, "plain error");
        let (text, count) = redact_secret_values(
            "-----BEGIN RSA PRIVATE KEY-----\nMIIB\n-----END RSA PRIVATE KEY----- tail",
        );
        assert_eq!(count, 1);
        assert_eq!(text, "[redacted] tail");
    }
}

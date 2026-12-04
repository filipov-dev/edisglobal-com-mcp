//! Ошибки вызова инструмента.
//!
//! Любая ошибка вызова возвращается MCP-клиенту как `CallToolResult` с `isError: true`
//! и текстом для агента на английском: агент должен понять, что исправить в аргументах
//! или что попросить у пользователя. Учётные данные в тексты ошибок не попадают: клиент
//! EDIS вырезает их из ответов, а сервер дополнительно проверяет итоговый текст.

use std::fmt;

use edisglobal_com_api::EdisError;
use edisglobal_com_api::spec::AccessLevel;

/// Ошибка вызова инструмента с текстом для агента.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError(String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToolError {}

impl From<EdisError> for ToolError {
    fn from(err: EdisError) -> Self {
        Self(describe_edis_error(&err))
    }
}

/// Подсказка для ошибки запроса, который мог изменить данные: сеть оборвалась или EDIS
/// ответил 5xx, когда запрос уже мог быть выполнен. Повтор мог бы второй раз переустановить
/// ОС, заменить диск или оформить заказ.
const UNKNOWN_OUTCOME: &str = " The request changes data and its result is unknown: it may \
    have been applied. Do not repeat it before checking the current state (for example \
    `kvm_details`, `kvm_power_state` or `order_services`), and tell the user.";

/// Текст ошибки клиента EDIS для агента: текст ошибки (он уже на английском) и подсказка,
/// что делать. Для чтения сбой сети и 5xx можно повторить.
pub fn describe_edis_error(err: &EdisError) -> String {
    describe_edis_error_for(err, AccessLevel::Read)
}

/// То же для запроса уровня `level`: у записи и удаления сбой сети, таймаут и 5xx —
/// «результат неизвестен», а не «повторите».
pub fn describe_edis_error_for(err: &EdisError, level: AccessLevel) -> String {
    let changes = level != AccessLevel::Read;
    let hint = match err {
        EdisError::Network(_) if changes => UNKNOWN_OUTCOME,
        EdisError::Network(_) => " Retry later; if it repeats, ask the user to check the network.",
        EdisError::Http { status, .. } => match status {
            400 | 422 => " Check the arguments against the tool schema.",
            404 => " Check the IDs and the path.",
            429 => " Rate limited: retry later.",
            500..=599 if changes => UNKNOWN_OUTCOME,
            500..=599 => " EDIS server error: retry later.",
            _ => "",
        },
        EdisError::Json(_) => {
            " The response shape is unexpected; do not repeat a request that \
             changes data without checking its result."
        }
        _ => "",
    };
    let mut text = err.to_string();
    if !text.ends_with('.') {
        text.push('.');
    }
    text.push_str(hint);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_have_hints() {
        let text = describe_edis_error(&EdisError::Http {
            status: 503,
            body: "busy".into(),
        });
        assert!(text.contains("HTTP 503: busy"), "{text}");
        assert!(text.contains("retry later"), "{text}");
        let text = ToolError::from(EdisError::NoCredentials {
            profile: "work".into(),
        });
        assert!(
            text.message().contains("auth login --profile work"),
            "{text}"
        );
        assert!(!text.message().ends_with(".."), "{text}");
    }

    /// Сбой сети или 5xx у изменяющего запроса — не повод повторять: результат неизвестен.
    #[test]
    fn failed_changes_are_not_retried_blindly() {
        let network = EdisError::Network("operation timed out".into());
        let busy = EdisError::Http {
            status: 502,
            body: "bad gateway".into(),
        };
        for level in [AccessLevel::Write, AccessLevel::Destructive] {
            for err in [&network, &busy] {
                let text = describe_edis_error_for(err, level);
                assert!(text.contains("result is unknown"), "{text}");
                assert!(text.contains("order_services"), "{text}");
                assert!(!text.to_lowercase().contains("retry later"), "{text}");
            }
        }
        let text = describe_edis_error_for(&network, AccessLevel::Read);
        assert!(text.contains("Retry later"), "{text}");
    }
}

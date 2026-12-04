//! Ошибки клиента EDIS Global.
//!
//! Тексты ошибок адресованы MCP-клиенту и не содержат секретов: пароль, email и
//! подпись сессии в них не попадают.

/// Предельный размер тела ответа, встраиваемого в [`EdisError::Http`]:
/// тело не-2xx попадает в ошибку только в пределах 8 КиБ.
pub const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// Ошибка клиента EDIS.
#[derive(Debug, thiserror::Error)]
pub enum EdisError {
    /// Сбой сети, соединения или HTTP-клиента; в тексте только диагностика reqwest.
    #[error("network error: {0}")]
    Network(String),

    /// EDIS отклонил вход: неверный email или пароль.
    #[error("EDIS Global rejected the login; sign in again with `edisglobal-com-mcp auth login`")]
    AuthRejected,

    /// Сессия kvm истекла и не восстановилась даже после повторного входа.
    #[error("the EDIS session has expired even after a new sign-in")]
    SessionExpired,

    /// В хранилище нет учётных данных профиля.
    #[error(
        "no credentials are stored for profile `{profile}`; store them with `edisglobal-com-mcp auth login --profile {profile}`"
    )]
    NoCredentials { profile: String },

    /// Системное хранилище учётных данных недоступно или запись повреждена.
    #[error("credential store error: {0}")]
    Store(String),

    /// EDIS ответил не-2xx; тело ошибки не длиннее [`MAX_ERROR_BODY_BYTES`].
    #[error("EDIS Global returned HTTP {status}: {body}")]
    Http { status: u16, body: String },

    /// EDIS вернул ошибку в теле ответа (`{"error": ...}`).
    #[error("EDIS Global returned an error: {0}")]
    Api(String),

    /// kvm_id не найден среди сессий аккаунта.
    #[error("kvm_id `{kvm_id}` is not among the account VPS; call `order_services` for the list")]
    UnknownKvm { kvm_id: String },

    /// На аккаунте нет VPS: Management API требует хотя бы одну активную машину.
    /// Если машина есть, а ответ пустой — форма ответа неожиданная; в лог
    /// сервера попадают ключи ответа без значений.
    #[error(
        "the EDIS auth response carries no VPS sessions: the account likely has no active VPS \
         (the Management API needs at least one); if you do have one, the response shape is \
         unexpected"
    )]
    NoVps,

    /// Тело ответа не разбирается как JSON.
    #[error("EDIS response is not valid JSON: {0}")]
    Json(String),

    /// Локальный файл для загрузки не открыть или не прочитать.
    #[error("cannot read the local file `{path}`: {reason}")]
    LocalFile { path: String, reason: String },

    /// Путь локального файла подменили между проверкой и открытием (символическая ссылка
    /// или другой файл): файл не отправлен.
    #[error("the local file `{0}` changed after its path was checked; nothing was sent")]
    LocalFileChanged(String),

    /// Тело ответа больше предела.
    #[error(
        "the EDIS response is larger than {limit} bytes and was not returned; narrow the \
         request or select less with the `jq` argument"
    )]
    TooLarge { limit: usize },

    /// Хост kvm вне `*.edisglobal.com`: произвольные хосты запрещены.
    #[error("the API host is outside *.edisglobal.com: `{0}`")]
    InvalidHost(String),

    /// Путь вне разрешённых префиксов kvm: произвольные пути панели запрещены.
    #[error(
        "only /kvm/v2/... and the PTR endpoints /get/ptr, /set/ptr, /del/ptr are allowed, got `{0}`"
    )]
    InvalidPath(String),
}

/// Тело не-2xx в тексте ошибки: не длиннее [`MAX_ERROR_BODY_BYTES`], обрезка идёт по
/// границе символа, чтобы не разорвать многобайтовый символ.
pub(crate) fn truncated_body(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if text.len() <= MAX_ERROR_BODY_BYTES {
        return text.into_owned();
    }
    let mut cut = MAX_ERROR_BODY_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut text = text[..cut].to_owned();
    text.push_str(" (truncated)");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_body_is_truncated_on_char_boundary() {
        // 5000 двухбайтовых символов = 10000 байт: лимит не пройдёт посреди символа.
        let body = "ё".repeat(5000);
        let text = truncated_body(body.as_bytes());
        assert!(
            text.len() <= MAX_ERROR_BODY_BYTES + " (truncated)".len(),
            "{}",
            text.len()
        );
        assert!(text.ends_with("(truncated)"));
        let cut = text.trim_end_matches(" (truncated)");
        assert!(cut.chars().all(|c| c == 'ё'), "символ разорван: {cut:?}");
    }

    #[test]
    fn short_body_stays_as_is() {
        assert_eq!(truncated_body(b"Bad gateway"), "Bad gateway");
        // Недопустимая UTF-8 последовательность заменяется без паники.
        assert_eq!(truncated_body(&[0xFF, 0xFE]), "\u{FFFD}\u{FFFD}");
    }
}

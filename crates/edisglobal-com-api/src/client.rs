//! Клиент кабинета EDIS Global: двухуровневая сессия и выполнение запросов.
//!
//! Границы безопасности:
//! - пароль уходит только в auth-запрос (`session_base`) и только POST-формой,
//!   не в query; order-запросы тоже несут email и пароль, но только в теле
//!   (форма или JSON), не в query;
//! - kvm-запросы идут только на `api_host` из ответа auth и только в домене
//!   `*.edisglobal.com`; путь — только `/kvm/v2/...` и PTR-троица `/get/ptr`,
//!   `/set/ptr`, `/del/ptr`; произвольные хосты и пути недоступны;
//! - EDIS stateless: cookie не нужны, каждая kvm-функция несёт `signature`,
//!   `kvm_id` и `valid_until`; сессии кэшируются по `kvm_id` и обновляются по
//!   истечении `valid_until`;
//! - пароль, email и подписи сессий вырезаются из текстов ошибок, чтобы не
//!   попасть в логи и ответы MCP-клиенту.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::Value;

use crate::credentials::{CredentialStore, EdisCredentials};
use crate::error::{EdisError, truncated_body};

/// Таймаут установки соединения: действует на все запросы, в том числе на загрузку файла.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Таймаут чтения (простоя соединения без данных): действует и на загрузку файла, у которой
/// нет общего таймаута — многогигабайтный образ не успел бы загрузиться за таймаут запроса.
pub const READ_TIMEOUT: Duration = Duration::from_secs(600);

/// Лимит тела ответа по умолчанию — 1 МиБ.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Чем заменяются секреты (пароль, подписи сессий) в текстах ошибок и ответах.
pub const SCRUBBED: &str = "[redacted]";

/// Разрешённый домен kvm-хостов: рабочий `api_host` приходит из ответа auth и
/// проверяется по этому суффиксу.
const KVM_HOST_SUFFIX: &str = "edisglobal.com";

/// Запас на расхождение часов: сессия считается истёкшей за 60 с до `valid_until`,
/// чтобы запрос не ушёл с уже просроченной подписью.
const SESSION_MARGIN_SECS: i64 = 60;

/// Пути PTR без префикса `/kvm/v2`: для них клиент дополнительно передаёт поле
/// `api_host`, как требует документация EDIS.
const PTR_PATHS: [&str; 3] = ["/get/ptr", "/set/ptr", "/del/ptr"];

/// Узел Looking Glass по умолчанию: публичный узел EDIS; каталог локаций
/// (`/api/v1/locations`) доступен на любом узле.
pub const DEFAULT_LG_NODE: &str = "at.edisglobal.com";

/// HTTP-метод запроса Looking Glass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LgMethod {
    Get,
    Post,
}

/// Сессия одного KVM VPS из ответа auth.
///
/// `Debug` не раскрывает подпись, чтобы она не попала в логи.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct KvmSession {
    /// Хост Management API этой VPS (например, `123456.edisglobal.com`); не
    /// статичен — меняется при миграции VPS, поэтому всегда берётся из ответа.
    pub api_host: String,
    /// Хост PTR/DNS API (`dns-api.edisglobal.com`); документация EDIS путает
    /// его с api_host: PTR-эндпоинты на api_host отвечают 400 (наблюдено на
    /// живой приёмке). `None` — PTR-маршрут падает назад на api_host.
    #[serde(default)]
    pub api_rdns: Option<String>,
    pub kvm_id: String,
    pub signature: String,
    /// Unix-время истечения сессии, секунды.
    pub valid_until: i64,
    pub suspended: Option<String>,
    pub description: Option<String>,
}

impl fmt::Debug for KvmSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KvmSession")
            .field("api_host", &self.api_host)
            .field("kvm_id", &self.kvm_id)
            .field("signature", &"***")
            .field("valid_until", &self.valid_until)
            .finish()
    }
}

impl KvmSession {
    /// Сессия ещё действует: до истечения больше запаса [`SESSION_MARGIN_SECS`].
    fn alive(&self, now: i64) -> bool {
        now + SESSION_MARGIN_SECS < self.valid_until
    }
}

/// Текущее Unix-время в секундах; сбой системных часов — не путь наружу.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Клиент кабинета EDIS Global.
///
/// Сессии kvm кэшируются между вызовами; при истечении или отказе 401/403
/// вызывающий ([`crate::client::EdisClient::ensure_session`] и ядро) обновляет
/// сессию реальным auth-запросом и повторяет один раз. Клон дёшев и делит с исходным
/// клиентом кэш сессий и известные секреты ([`EdisClient::with_response_limit`]).
#[derive(Clone)]
pub struct EdisClient {
    http: reqwest::Client,
    /// Сервер аутентификации: единственный получатель пароля.
    session_base: reqwest::Url,
    /// Order API: каталог, баланс, заказы.
    order_base: reqwest::Url,
    store: Arc<dyn CredentialStore>,
    profile: String,
    max_response_bytes: usize,
    /// Таймаут одного запроса; `None` — без таймаута.
    timeout: Option<Duration>,
    /// Суффикс разрешённых kvm-хостов; переопределяется только в тестах,
    /// чтобы wiremock на 127.0.0.1 проходил проверку домена.
    kvm_suffix: &'static str,
    /// Сессии kvm по `kvm_id`, общий для всех вызовов (и клонов) кэш.
    sessions: Arc<Mutex<HashMap<String, KvmSession>>>,
    /// Пароль аккаунта, когда он уже прочитан из хранилища: его значение вырезается из
    /// ответов ([`EdisClient::scrub`]), даже если EDIS его отразил.
    password: Arc<Mutex<Option<String>>>,
}

/// Суффикс kvm-хостов по умолчанию: документированный домен EDIS.
pub const DEFAULT_KVM_SUFFIX: &str = KVM_HOST_SUFFIX;

impl EdisClient {
    /// Клиент кабинета по адресам сущностей из снимка и учётным данным профиля
    /// в `store`. `max_response_bytes` — лимит тела ответа
    /// ([`DEFAULT_MAX_RESPONSE_BYTES`] обычно достаточен).
    pub fn new(
        session_base: reqwest::Url,
        order_base: reqwest::Url,
        store: Arc<dyn CredentialStore>,
        profile: String,
        max_response_bytes: usize,
    ) -> Result<Self, EdisError> {
        Self::with_kvm_suffix(
            session_base,
            order_base,
            store,
            profile,
            max_response_bytes,
            KVM_HOST_SUFFIX,
        )
    }

    /// [`EdisClient::new`] с другим суффиксом kvm-хостов. Только для тестов
    /// (`#[doc(hidden)]`): подмена домена — ослабление границы безопасности.
    #[doc(hidden)]
    pub fn with_kvm_suffix(
        session_base: reqwest::Url,
        order_base: reqwest::Url,
        store: Arc<dyn CredentialStore>,
        profile: String,
        max_response_bytes: usize,
        kvm_suffix: &'static str,
    ) -> Result<Self, EdisError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .user_agent(format!("edisglobal-com-mcp/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| EdisError::Network(err.to_string()))?;
        Ok(Self {
            http,
            session_base,
            order_base,
            store,
            profile,
            max_response_bytes,
            timeout: None,
            kvm_suffix,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            password: Arc::new(Mutex::new(None)),
        })
    }

    /// Тот же клиент с таймаутом каждого запроса.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Копия клиента с другим пределом тела ответа (кэш сессий общий): фильтр `jq`
    /// читает ответ больше предела агента, а предел применяет к своему результату.
    pub fn with_response_limit(&self, max_response_bytes: usize) -> Self {
        Self {
            max_response_bytes,
            ..self.clone()
        }
    }

    /// Предел тела ответа, байт.
    pub fn max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    /// Профиль, учётные данные которого использует клиент.
    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// Заменяет в тексте известные секреты (пароль аккаунта, подписи сессий) на
    /// [`SCRUBBED`]: защита в глубину для всего, что уходит агенту.
    pub fn scrub(&self, text: String) -> String {
        let password = self.password.lock().ok().and_then(|cached| cached.clone());
        let secrets = self.secrets(password.as_deref());
        if secrets.iter().any(|secret| text.contains(secret.as_str())) {
            self.clean(&secrets, text)
        } else {
            text
        }
    }

    /// Выполняет запрос с таймаутом клиента.
    async fn send(&self, mut request: reqwest::Request) -> Result<reqwest::Response, EdisError> {
        if let Some(timeout) = self.timeout {
            *request.timeout_mut() = Some(timeout);
        }
        self.execute(request).await
    }

    /// Выполняет запрос без общего таймаута: только [`CONNECT_TIMEOUT`] и [`READ_TIMEOUT`].
    async fn execute(&self, request: reqwest::Request) -> Result<reqwest::Response, EdisError> {
        self.http
            .execute(request)
            .await
            .map_err(|err| EdisError::Network(err.to_string()))
    }

    /// Создаёт сессии для всех VPS аккаунта: POST auth-формой (`email`, `pw`),
    /// пароль уходит только в теле. Обновляет кэш сессий и возвращает полный
    /// список; он же — проверка учётных данных для TUI.
    pub async fn refresh_sessions(&self) -> Result<Vec<KvmSession>, EdisError> {
        let credentials = self.credentials()?;
        let form = [
            ("email".to_owned(), credentials.email().to_owned()),
            ("pw".to_owned(), credentials.password().to_owned()),
        ];
        let secrets = self.secrets(Some(credentials.password()));
        let url = self.join(&self.session_base, crate::spec::AUTH_PATH)?;
        let request = self
            .http
            .post(url)
            .form(&form)
            .build()
            .map_err(|err| EdisError::Network(err.to_string()))?;
        let response = self.send(request).await?;
        let status = response.status();
        let body = self.read_body(response).await?;

        // Отказ входа EDIS оформляет статусами 400/401; остальное — прозрачная
        // ошибка HTTP с обрезанным телом.
        if status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::UNAUTHORIZED
        {
            return Err(EdisError::AuthRejected);
        }
        if !status.is_success() {
            return Err(EdisError::Http {
                status: status.as_u16(),
                body: self.clean(&secrets, truncated_body(&body)),
            });
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|err| EdisError::Json(self.clean(&secrets, err.to_string())))?;
        // Ключи верхнего уровня в лог помогают диагностике неожиданных форм
        // ответа: имена полей секретами не являются, значений здесь нет.
        if let Some(object) = value.as_object() {
            let keys: Vec<&String> = object.keys().collect();
            tracing::debug!(?keys, "auth response top-level keys");
        }
        // Явный статус ошибки в теле (без поля error): показываем message как есть.
        if value.get("status").and_then(Value::as_str) == Some("error") {
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the auth request failed")
                .to_owned();
            return Err(EdisError::Api(self.clean(&secrets, message)));
        }
        if let Some(message) = error_message(&value) {
            // Ошибка в теле ответа auth трактуется как отклонённые учётные
            // данные: документированные отказы входа EDIS приходят так.
            let _ = self.clean(&secrets, message);
            return Err(EdisError::AuthRejected);
        }
        let sessions = parse_sessions(&value).map_err(|err| match err {
            // Пустые data — аккаунт без VPS: не сбой разбора, а состояние с
            // понятным текстом.
            AuthParse::NoVps => EdisError::NoVps,
            AuthParse::Malformed(text) => EdisError::Api(self.clean(&secrets, text)),
        })?;
        let count = sessions.len();
        if let Ok(mut cache) = self.sessions.lock() {
            *cache = sessions
                .iter()
                .map(|session| (session.kvm_id.clone(), session.clone()))
                .collect();
        }
        // В лог не попадают ни подписи, ни хосты: только количество.
        tracing::debug!(count, "auth session refreshed");
        Ok(sessions)
    }

    /// Сессия kvm по `kvm_id`: из кэша, если ещё действительна, иначе — новый
    /// auth-запрос. `kvm_id` берётся из аргументов инструмента, поэтому не
    /// найденный id — понятная ошибка агенту, а не сбой.
    pub async fn ensure_session(&self, kvm_id: &str) -> Result<KvmSession, EdisError> {
        if let Some(session) = self.cached_session(kvm_id) {
            return Ok(session);
        }
        let sessions = self.refresh_sessions().await?;
        sessions
            .into_iter()
            .find(|session| session.kvm_id == kvm_id)
            .ok_or_else(|| EdisError::UnknownKvm {
                kvm_id: kvm_id.to_owned(),
            })
    }

    /// Забывает сессию kvm: после отказа 401/403 следующий вызов пере-входит.
    pub fn invalidate_session(&self, kvm_id: &str) {
        if let Ok(mut cache) = self.sessions.lock() {
            cache.remove(kvm_id);
        }
    }

    /// Сессия из кэша, если она ещё действительна.
    fn cached_session(&self, kvm_id: &str) -> Option<KvmSession> {
        let now = unix_now();
        self.lock_sessions()
            .ok()?
            .get(kvm_id)
            .filter(|session| session.alive(now))
            .cloned()
    }

    fn lock_sessions(&self) -> Result<MutexGuard<'_, HashMap<String, KvmSession>>, EdisError> {
        self.sessions
            .lock()
            .map_err(|_| EdisError::Network("the session cache is poisoned".to_owned()))
    }

    /// Выполняет kvm-функцию Management API: POST-формой на `api_host` сессии,
    /// `signature`, `kvm_id` и `valid_until` клиент добавляет сам. Ответ 401/403
    /// — [`EdisError::SessionExpired`]: вызывающий обновляет сессию и повторяет.
    pub async fn kvm_call(
        &self,
        session: &KvmSession,
        path: &str,
        form: &[(String, String)],
    ) -> Result<Value, EdisError> {
        validate_path(path)?;
        // PTR-эндпоинты живут на отдельном rdns-хосте: на api_host они
        // отвечают 400 (документация EDIS здесь неточна).
        let ptr = PTR_PATHS.contains(&path);
        let base_host = if ptr {
            session.api_rdns.as_deref().unwrap_or(&session.api_host)
        } else {
            &session.api_host
        };
        let url = self.kvm_url(base_host, path)?;
        let mut fields = Vec::with_capacity(form.len() + 4);
        fields.push(("signature".to_owned(), session.signature.clone()));
        fields.push(("kvm_id".to_owned(), session.kvm_id.clone()));
        fields.push(("valid_until".to_owned(), session.valid_until.to_string()));
        // PTR-эндпоинты требуют и поле api_host (значение — Management-хост).
        if ptr {
            fields.push(("api_host".to_owned(), session.api_host.clone()));
        }
        fields.extend(form.iter().cloned());

        let secrets = self.secrets(None);
        let request = self
            .http
            .post(url)
            .form(&fields)
            .build()
            .map_err(|err| EdisError::Network(err.to_string()))?;
        let response = self.send(request).await?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(EdisError::SessionExpired);
        }
        let body = self.read_body(response).await?;
        if !status.is_success() {
            return Err(EdisError::Http {
                status: status.as_u16(),
                body: self.clean(&secrets, truncated_body(&body)),
            });
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|err| EdisError::Json(self.clean(&secrets, err.to_string())))?;
        if let Some(message) = error_message(&value) {
            return Err(EdisError::Api(self.clean(&secrets, message)));
        }
        Ok(value)
    }

    /// Загружает qcow2-образ и заменяет им диск VPS: multipart/form-data на
    /// `api_host` сессии со служебными полями; `yes_purge_all_my_data=1`
    /// клиент ставит сам — подтверждением служит `confirm` реестра.
    ///
    /// `file_path` — канонический путь, проверенный политикой файлов ядра. Файл
    /// открывается один раз и проверяется ([`open_verified`]), содержимое
    /// читается потоково из проверенного дескриптора. Общего таймаута у
    /// загрузки нет: действуют только [`CONNECT_TIMEOUT`] и [`READ_TIMEOUT`].
    pub async fn kvm_upload(
        &self,
        session: &KvmSession,
        path: &str,
        form: &[(String, String)],
        file_path: &std::path::Path,
    ) -> Result<Value, EdisError> {
        validate_path(path)?;
        let url = self.kvm_url(&session.api_host, path)?;
        let (file, len) = open_verified(file_path).await?;
        let file_name: String = file_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("disk.qcow2")
            .chars()
            .map(|c| if c.is_control() { '_' } else { c })
            .collect();

        let mut multipart = reqwest::multipart::Form::new()
            .text("signature", session.signature.clone())
            .text("kvm_id", session.kvm_id.clone())
            .text("valid_until", session.valid_until.to_string())
            .text("yes_purge_all_my_data", "1");
        for (name, value) in form {
            multipart = multipart.text(name.clone(), value.clone());
        }
        multipart = multipart.part(
            "file",
            reqwest::multipart::Part::stream_with_length(file, len).file_name(file_name),
        );

        let secrets = self.secrets(None);
        let request = self
            .http
            .post(url)
            .multipart(multipart)
            .build()
            .map_err(|err| EdisError::Network(err.to_string()))?;
        let response = self.execute(request).await?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(EdisError::SessionExpired);
        }
        let body = self.read_body(response).await?;
        if !status.is_success() {
            return Err(EdisError::Http {
                status: status.as_u16(),
                body: self.clean(&secrets, truncated_body(&body)),
            });
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|err| EdisError::Json(self.clean(&secrets, err.to_string())))?;
        if let Some(message) = error_message(&value) {
            return Err(EdisError::Api(self.clean(&secrets, message)));
        }
        Ok(value)
    }

    /// Выполняет функцию Looking Glass API с узла `node` (публичный API без
    /// аутентификации; `None` — узел по умолчанию [`DEFAULT_LG_NODE`]). GET
    /// уходит параметрами query, POST с `json = true` — JSON-телом; узел
    /// проверяется по суффиксу `*.edisglobal.com`, путь — только `/api/v1/...`.
    pub async fn lg_call(
        &self,
        node: Option<&str>,
        method: LgMethod,
        path: &str,
        params: &[(String, String)],
        json: bool,
    ) -> Result<Value, EdisError> {
        if !path.starts_with("/api/v1/") || !is_plain_path(path) {
            return Err(EdisError::InvalidPath(path.to_owned()));
        }
        let node = node
            .filter(|node| !node.is_empty())
            .unwrap_or(DEFAULT_LG_NODE);
        let base = if node.contains("://") {
            reqwest::Url::parse(node)
                .map_err(|err| EdisError::InvalidHost(format!("{node}: {err}")))?
        } else {
            reqwest::Url::parse(&format!("https://{node}"))
                .map_err(|err| EdisError::InvalidHost(format!("{node}: {err}")))?
        };
        let host = base.host_str().unwrap_or_default();
        if !(host == self.kvm_suffix || host.ends_with(&format!(".{}", self.kvm_suffix))) {
            return Err(EdisError::InvalidHost(host.to_owned()));
        }
        let url = self.join(&base, path)?;
        let builder = match method {
            LgMethod::Get => self.http.get(url).query(params),
            LgMethod::Post if json => {
                // Все параметры Looking Glass — строки по документации:
                // числовой авто-typing здесь не нужен и вреден ("4" — строка).
                let mut body = serde_json::Map::new();
                for (name, value) in params {
                    body.insert(name.clone(), Value::String(value.clone()));
                }
                self.http.post(url).json(&Value::Object(body))
            }
            // На снимке Looking Glass POST только с JSON-телом; иное —
            // ошибка снимка.
            LgMethod::Post => {
                return Err(EdisError::InvalidPath(format!(
                    "{path}: POST without a JSON body is not supported"
                )));
            }
        };
        let request = builder
            .build()
            .map_err(|err| EdisError::Network(err.to_string()))?;
        let response = self.send(request).await?;
        let status = response.status();
        let body = self.read_body(response).await?;
        if !status.is_success() {
            return Err(EdisError::Http {
                status: status.as_u16(),
                body: truncated_body(&body),
            });
        }
        let value: Value =
            serde_json::from_slice(&body).map_err(|err| EdisError::Json(err.to_string()))?;
        if let Some(message) = error_message(&value) {
            return Err(EdisError::Api(message));
        }
        Ok(value)
    }

    /// Выполняет функцию Order API: email и пароль клиент добавляет сам, в форму
    /// (`json = false`), в JSON-тело (`json = true`) или multipart-формой
    /// (`multipart = true`); в query учётные данные не уходят никогда.
    pub async fn order_call(
        &self,
        path: &str,
        json: bool,
        multipart: bool,
        params: &[(String, String)],
    ) -> Result<Value, EdisError> {
        validate_order_path(path)?;
        let url = self.join(&self.order_base, path)?;
        let credentials = self.credentials()?;
        let secrets = self.secrets(Some(credentials.password()));
        let request = if multipart {
            let mut form = reqwest::multipart::Form::new()
                .text("email", credentials.email().to_owned())
                .text("pw", credentials.password().to_owned());
            for (name, value) in params {
                form = form.text(name.clone(), value.clone());
            }
            self.http
                .post(url)
                .multipart(form)
                .build()
                .map_err(|err| EdisError::Network(err.to_string()))?
        } else if json {
            let mut body = serde_json::Map::new();
            body.insert(
                "email".to_owned(),
                Value::String(credentials.email().to_owned()),
            );
            body.insert(
                "pw".to_owned(),
                Value::String(credentials.password().to_owned()),
            );
            for (name, value) in params {
                body.insert(name.clone(), json_value(value));
            }
            self.http
                .post(url)
                .json(&Value::Object(body))
                .build()
                .map_err(|err| EdisError::Network(err.to_string()))?
        } else {
            let mut fields = Vec::with_capacity(params.len() + 2);
            fields.push(("email".to_owned(), credentials.email().to_owned()));
            fields.push(("pw".to_owned(), credentials.password().to_owned()));
            fields.extend(params.iter().cloned());
            self.http
                .post(url)
                .form(&fields)
                .build()
                .map_err(|err| EdisError::Network(err.to_string()))?
        };
        let response = self.send(request).await?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            // Order API авторизуется каждым запросом: отказ 401/403 — неверные
            // креды, а не истёкшая сессия.
            return Err(EdisError::AuthRejected);
        }
        let body = self.read_body(response).await?;
        if !status.is_success() {
            return Err(EdisError::Http {
                status: status.as_u16(),
                body: self.clean(&secrets, truncated_body(&body)),
            });
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|err| EdisError::Json(self.clean(&secrets, err.to_string())))?;
        if let Some(message) = error_message(&value) {
            return Err(EdisError::Api(self.clean(&secrets, message)));
        }
        Ok(value)
    }

    /// Учётные данные профиля из хранилища.
    pub(crate) fn credentials(&self) -> Result<EdisCredentials, EdisError> {
        match self.store.load(&self.profile) {
            Ok(Some(credentials)) => {
                if let Ok(mut cached) = self.password.lock() {
                    *cached = Some(credentials.password().to_owned());
                }
                Ok(credentials)
            }
            Ok(None) => Err(EdisError::NoCredentials {
                profile: self.profile.clone(),
            }),
            Err(err) => Err(EdisError::Store(err.to_string())),
        }
    }

    /// URL kvm: база из `api_host` сессии (только `*.edisglobal.com`), путь
    /// добавляется сегментом, а не заменяет последний.
    fn kvm_url(&self, api_host: &str, path: &str) -> Result<reqwest::Url, EdisError> {
        let base = if api_host.contains("://") {
            reqwest::Url::parse(api_host)
                .map_err(|err| EdisError::InvalidHost(format!("{api_host}: {err}")))?
        } else {
            reqwest::Url::parse(&format!("https://{api_host}"))
                .map_err(|err| EdisError::InvalidHost(format!("{api_host}: {err}")))?
        };
        let host = base.host_str().unwrap_or_default();
        if !(host == self.kvm_suffix || host.ends_with(&format!(".{}", self.kvm_suffix))) {
            return Err(EdisError::InvalidHost(host.to_owned()));
        }
        self.join(&base, path)
    }

    /// URL базы со слэшем в конце пути, чтобы `join` добавил, а не заменил
    /// последний сегмент.
    fn join(&self, base: &reqwest::Url, path: &str) -> Result<reqwest::Url, EdisError> {
        let mut base = base.clone();
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        base.join(path.trim_start_matches('/'))
            .map_err(|err| EdisError::Network(format!("bad path `{path}`: {err}")))
    }

    /// Читает тело ответа в пределах `max_response_bytes`; переполнение —
    /// [`EdisError::TooLarge`] (тело целиком не скачивается).
    async fn read_body(&self, mut response: reqwest::Response) -> Result<Vec<u8>, EdisError> {
        let max = self.max_response_bytes;
        if let Some(len) = response.content_length()
            && len > max as u64
        {
            return Err(EdisError::TooLarge { limit: max });
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| EdisError::Network(err.to_string()))?
        {
            if body.len() + chunk.len() > max {
                return Err(EdisError::TooLarge { limit: max });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Секреты текущего запроса: пароль, email и подписи всех кэшированных
    /// сессий. Попадают в тексты ошибок только в вырезанном виде.
    fn secrets(&self, password: Option<&str>) -> Vec<String> {
        let mut secrets = Vec::new();
        if let Some(password) = password
            && !password.is_empty()
        {
            secrets.push(password.to_owned());
        }
        if let Ok(cache) = self.sessions.lock() {
            secrets.extend(cache.values().map(|session| session.signature.clone()));
        }
        secrets.retain(|secret| !secret.is_empty());
        secrets
    }

    /// Заменяет секреты в тексте на [`SCRUBBED`].
    fn clean(&self, secrets: &[String], text: impl Into<String>) -> String {
        let mut text = text.into();
        for secret in secrets {
            text = text.replace(secret.as_str(), SCRUBBED);
        }
        text
    }
}

impl fmt::Debug for EdisClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Хранилище, кэш сессий и суффикс в отладочный вывод не попадают.
        f.debug_struct("EdisClient")
            .field("session_base", &self.session_base.as_str())
            .field("order_base", &self.order_base.as_str())
            .field("profile", &self.profile)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Ошибка разбора ответа auth: пустые `data` — аккаунт без VPS (состояние с
/// понятным текстом), остальное — неожиданная форма ответа.
#[derive(Debug)]
enum AuthParse {
    NoVps,
    Malformed(String),
}

/// Разбирает ответ auth: объект `data` с записью на каждый VPS аккаунта.
/// Пустой или отсутствующий `data` — аккаунт без VPS: документация этот
/// случай не описывает, на живой приёмке (2026-12-01) он встретился.
fn parse_sessions(value: &Value) -> Result<Vec<KvmSession>, AuthParse> {
    let data = match value.get("data") {
        None | Some(Value::Null) => return Err(AuthParse::NoVps),
        Some(Value::Object(map)) if map.is_empty() => return Err(AuthParse::NoVps),
        Some(Value::Array(list)) if list.is_empty() => return Err(AuthParse::NoVps),
        Some(Value::Object(map)) => map,
        Some(other) => {
            return Err(AuthParse::Malformed(format!(
                "the auth response data is {}, expected an object",
                json_type_name(other)
            )));
        }
    };
    let mut sessions = Vec::new();
    for entry in data.values() {
        let session: KvmSession = serde_json::from_value(entry.clone()).map_err(|err| {
            AuthParse::Malformed(format!("the auth response data is malformed: {err}"))
        })?;
        if session.kvm_id.is_empty() || session.api_host.is_empty() || session.signature.is_empty()
        {
            return Err(AuthParse::Malformed(
                "the auth response data is missing session fields".to_owned(),
            ));
        }
        sessions.push(session);
    }
    Ok(sessions)
}

/// Имя типа JSON для текста ошибки разбора.
fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Сообщение ошибки EDIS: поле `message` ответа, иначе поле `error` (строка или
/// объект). `Some` — только если ответ действительно об ошибке (`status` не
/// `success`).
fn error_message(value: &Value) -> Option<String> {
    if value.get("status").and_then(Value::as_str) == Some("success") {
        return None;
    }
    let top_message = value
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty());
    if let Some(message) = top_message {
        return Some(message.to_owned());
    }
    let error = value.get("error")?;
    match error {
        Value::String(message) if !message.is_empty() => Some(message.clone()),
        Value::Object(_) => {
            let message = error.get("message").and_then(Value::as_str);
            Some(match message {
                Some(message) => message.to_owned(),
                None => error.to_string(),
            })
        }
        other if !other.is_null() => Some(other.to_string()),
        _ => None,
    }
}

/// Значение JSON-тела order-запроса из строкового аргумента инструмента: числа
/// и булевы EDIS ждёт типизированными, поэтому они распознаются.
fn json_value(text: &str) -> Value {
    if let Ok(number) = text.parse::<i64>() {
        return Value::Number(number.into());
    }
    match text {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => Value::String(text.to_owned()),
    }
}

/// Путь kvm-функции: только префикс `/kvm/v2/` и PTR-троица, без `..`.
fn validate_path(path: &str) -> Result<(), EdisError> {
    let allowed = path.starts_with("/kvm/v2/") || PTR_PATHS.contains(&path);
    if !allowed || !is_plain_path(path) {
        return Err(EdisError::InvalidPath(path.to_owned()));
    }
    Ok(())
}

/// Путь order-функции: только префикс `/kvm/v2/`, без `..`.
fn validate_order_path(path: &str) -> Result<(), EdisError> {
    if !path.starts_with("/kvm/v2/") || !is_plain_path(path) {
        return Err(EdisError::InvalidPath(path.to_owned()));
    }
    Ok(())
}

/// Путь без кодирования и нормализации: только `/`, ASCII-буквы, цифры, `_`, `-` и `.`;
/// без пустых сегментов и сегментов `.` и `..`. Процентное кодирование (`actio%6E`,
/// `%2e%2e`) запрещено целиком: URL-парсер и сервер EDIS раскодируют его, и путь прошёл бы
/// сравнение со снимком (уровень доступа, запрет auth и multipart) под чужим видом. Путей
/// EDIS, которым нужны другие символы, в снимке нет.
pub fn is_plain_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    rest.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    })
}

/// Открывает локальный файл для загрузки и проверяет, что открыт именно файл по этому
/// пути: путь по-прежнему канонический (без символических ссылок) и указывает на тот же
/// файл, что открытый дескриптор. Так закрыта гонка между проверкой пути в ядре и
/// открытием: подмена файла или каталога ссылкой наружу даёт
/// [`EdisError::LocalFileChanged`], и ничего не отправляется. Возвращает файл и его размер.
async fn open_verified(path: &std::path::Path) -> Result<(tokio::fs::File, u64), EdisError> {
    let shown = path.display().to_string();
    let io = |err: std::io::Error| EdisError::LocalFile {
        path: shown.clone(),
        reason: err.to_string(),
    };
    let file = tokio::fs::File::open(path).await.map_err(io)?;
    let opened = file.metadata().await.map_err(io)?;
    if !opened.is_file() {
        return Err(EdisError::LocalFile {
            path: shown,
            reason: "not a regular file".to_owned(),
        });
    }
    let changed = || EdisError::LocalFileChanged(path.display().to_string());
    let canonical = tokio::fs::canonicalize(path).await.map_err(|_| changed())?;
    if canonical != path {
        return Err(changed());
    }
    let current = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|_| changed())?;
    if current.file_type().is_symlink() || !same_file(&current, &opened) {
        return Err(changed());
    }
    Ok((file, opened.len()))
}

/// Один и тот же файл: устройство и inode.
#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Без inode (Windows) сравниваются тип, размер и время изменения: подмену на другой файл
/// это обнаруживает в большинстве случаев, а символическую ссылку отсекает проверка
/// канонического пути.
#[cfg(not(unix))]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.is_file() == b.is_file() && a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::InMemoryStore;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};

    const EMAIL: &str = "tester@example.com";
    const PASSWORD: &str = "test-password-LEAKCHECK-1";
    const SIGNATURE: &str = "test-signature-1";
    /// kvm_id в тестах вымышленный: формат EDIS (`kvm_<account>_<id>`) не
    /// контракту клиента не нужен.
    const KVM_ID: &str = "kvm_100001_100001";

    /// Тело запроса содержит все перечисленные фрагменты (форма urlencoded).
    struct BodyContains(&'static [&'static str]);

    impl Match for BodyContains {
        fn matches(&self, request: &Request) -> bool {
            let body = String::from_utf8_lossy(&request.body).into_owned();
            self.0.iter().all(|part| body.contains(part))
        }
    }

    /// Ответ auth с одной VPS; `valid_until` задаётся относительно текущего
    /// времени, чтобы проверять и живые, и истёкшие сессии. `api_host` — адрес
    /// мока (со схемой): kvm-запросы теста должны идти в wiremock, а не в сеть.
    fn auth_body(valid_until_in: i64, api_host: &str) -> Value {
        json!({
            "status": "success",
            "data": {
                "kvm_100001_100001": {
                    "api_host": api_host,
                    "kvm_id": KVM_ID,
                    "signature": SIGNATURE,
                    "valid_until": unix_now() + valid_until_in,
                    "suspended": "n",
                    "description": "test-vps"
                }
            }
        })
    }

    /// Клиент с тестовым суффиксом kvm-хостов: wiremock живёт на 127.0.0.1.
    fn client_at(
        session: &MockServer,
        order: &MockServer,
        max_response_bytes: usize,
    ) -> EdisClient {
        let store = Arc::new(InMemoryStore::new());
        store
            .save("default", &EdisCredentials::new(EMAIL, PASSWORD))
            .unwrap();
        EdisClient::with_kvm_suffix(
            session.uri().parse().unwrap(),
            order.uri().parse().unwrap(),
            store,
            "default".to_owned(),
            max_response_bytes,
            "127.0.0.1",
        )
        .unwrap()
    }

    fn client_with_store_at(
        session: &MockServer,
        order: &MockServer,
        store: Arc<dyn CredentialStore>,
    ) -> EdisClient {
        EdisClient::with_kvm_suffix(
            session.uri().parse().unwrap(),
            order.uri().parse().unwrap(),
            store,
            "default".to_owned(),
            DEFAULT_MAX_RESPONSE_BYTES,
            "127.0.0.1",
        )
        .unwrap()
    }

    async fn mount_auth(server: &MockServer, body: Value, times: usize) {
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/auth"))
            .and(BodyContains(&[
                "email=tester%40example.com",
                "pw=test-password-LEAKCHECK-1",
            ]))
            .respond_with(move |_req: &Request| {
                // Пароль в query не уходит никогда.
                ResponseTemplate::new(200).set_body_json(body.clone())
            })
            // up_to_n_times обязателен: expect только проверяет число, но не
            // останавливает матчинг, и второй auth ушёл бы в первый мок.
            .up_to_n_times(times as u64)
            .expect(times as u64)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn session_is_cached_and_carried_to_kvm_call() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;
        // kvm-вызов несёт подпись, kvm_id и valid_until формой; их нет в query.
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/power"))
            .respond_with(|req: &Request| {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                assert!(body.contains(&format!("signature={SIGNATURE}")), "{body}");
                assert!(body.contains(&format!("kvm_id={KVM_ID}")), "{body}");
                assert!(body.contains("valid_until="), "{body}");
                assert!(!req.url.as_str().contains(SIGNATURE), "{}", req.url);
                ResponseTemplate::new(200).set_body_json(json!({"status": "success"}))
            })
            .expect(1)
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = client.ensure_session(KVM_ID).await.unwrap();
        let value = client
            .kvm_call(&session, "/kvm/v2/get/power", &[])
            .await
            .unwrap();
        assert_eq!(value["status"], "success");
        // Второй ensure_session берёт сессию из кэша: запросов ровно два —
        // auth и kvm-вызов, третий не добавляет.
        let _ = client.ensure_session(KVM_ID).await.unwrap();
        assert_eq!(session_server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn expired_session_triggers_reauth() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        // Первый ответ — уже истёкшая сессия, второй — свежая.
        mount_auth(
            &session_server,
            auth_body(-100, session_server.uri().as_str()),
            1,
        )
        .await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        // Кладём истёкшую сессию в кэш первого auth-запросом.
        let _ = client.ensure_session(KVM_ID).await.unwrap();
        // Истёкшая сессия не переиспользуется: второй вызов пере-входит.
        let fresh = client.ensure_session(KVM_ID).await.unwrap();
        assert!(fresh.alive(unix_now()));
        // Третий вызов снова из кэша: auth-запросов ровно два.
        let _ = client.ensure_session(KVM_ID).await.unwrap();
        assert_eq!(session_server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn kvm_401_is_session_expired() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/power"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = client.ensure_session(KVM_ID).await.unwrap();
        let err = client
            .kvm_call(&session, "/kvm/v2/get/power", &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::SessionExpired), "{err:?}");
    }

    #[tokio::test]
    async fn ptr_call_injects_api_host_field() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/get/ptr"))
            .respond_with(|req: &Request| {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                // Поле api_host — адрес сессии (у теста это адрес мока).
                assert!(body.contains("api_host="), "{body}");
                assert!(body.contains("127.0.0.1"), "{body}");
                assert!(body.contains("ip=%5B%22198.51.100.1%22%5D"), "{body}");
                ResponseTemplate::new(200).set_body_json(json!({"status": "success"}))
            })
            .expect(1)
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = client.ensure_session(KVM_ID).await.unwrap();
        let ip = r#"["198.51.100.1"]"#.to_owned();
        client
            .kvm_call(&session, "/get/ptr", &[("ip".to_owned(), ip)])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn order_form_injects_credentials_not_in_query() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/locations"))
            .respond_with(|req: &Request| {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                assert!(body.contains("email=tester%40example.com"), "{body}");
                assert!(body.contains("pw=test-password-LEAKCHECK-1"), "{body}");
                assert!(!req.url.as_str().contains(EMAIL), "{}", req.url);
                assert!(!req.url.as_str().contains(PASSWORD), "{}", req.url);
                ResponseTemplate::new(200).set_body_json(json!({"status": "success"}))
            })
            .expect(1)
            .mount(&order_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let value = client
            .order_call("/kvm/v2/get/locations", false, false, &[])
            .await
            .unwrap();
        assert_eq!(value["status"], "success");
        assert_eq!(order_server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn order_json_body_carries_typed_params() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/add/upgrade"))
            .respond_with(|req: &Request| {
                let body: Value = serde_json::from_slice(&req.body).unwrap();
                assert_eq!(body["email"], EMAIL, "{body}");
                assert_eq!(body["pw"], PASSWORD, "{body}");
                // newpid распознан как число, а не строка.
                assert_eq!(body["newpid"], json!(1502), "{body}");
                assert_eq!(body["newbillingcycle"], "monthly", "{body}");
                ResponseTemplate::new(200).set_body_json(json!({"status": "success"}))
            })
            .expect(1)
            .mount(&order_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        client
            .order_call(
                "/kvm/v2/add/upgrade",
                true,
                false,
                &[
                    ("kvmid".to_owned(), KVM_ID.to_owned()),
                    ("newpid".to_owned(), "1502".to_owned()),
                    ("newbillingcycle".to_owned(), "monthly".to_owned()),
                ],
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn order_401_is_auth_rejected() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/services"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&order_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let err = client
            .order_call("/kvm/v2/get/services", true, false, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::AuthRejected), "{err:?}");
    }

    #[tokio::test]
    async fn rejected_login_is_auth_rejected_without_password() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        // EDIS «отражает» пароль в сообщении ошибки — проверяем вырезание.
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/auth"))
            .respond_with(|req: &Request| {
                assert!(!req.url.as_str().contains(PASSWORD), "{}", req.url);
                ResponseTemplate::new(401).set_body_json(json!({
                    "error": "Unauthorized",
                    "code": 401,
                    "message": format!("bad credentials: {PASSWORD}")
                }))
            })
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let err = client.refresh_sessions().await.unwrap_err();
        assert!(matches!(err, EdisError::AuthRejected), "{err:?}");
        assert!(!err.to_string().contains(PASSWORD), "{err}");
        assert!(!format!("{err:?}").contains(PASSWORD), "{err:?}");
    }

    #[tokio::test]
    async fn missing_credentials_fail_without_request() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&session_server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&order_server)
            .await;

        let client = client_with_store_at(
            &session_server,
            &order_server,
            Arc::new(InMemoryStore::new()),
        );
        let err = client.refresh_sessions().await.unwrap_err();
        assert!(matches!(err, EdisError::NoCredentials { .. }), "{err:?}");
        let err = client
            .order_call("/kvm/v2/get/locations", false, false, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::NoCredentials { .. }), "{err:?}");
        assert_eq!(session_server.received_requests().await.unwrap().len(), 0);
        assert_eq!(order_server.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn unknown_kvm_id_is_reported_after_auth() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let err = client
            .ensure_session("kvm_000000_000000")
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::UnknownKvm { .. }), "{err:?}");
        assert!(err.to_string().contains("order_services"), "{err}");
    }

    #[tokio::test]
    async fn foreign_kvm_host_is_rejected_without_request() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = KvmSession {
            api_host: "evil.example.com".to_owned(),
            api_rdns: Some("evil.example.com".to_owned()),
            kvm_id: KVM_ID.to_owned(),
            signature: SIGNATURE.to_owned(),
            valid_until: unix_now() + 3600,
            suspended: None,
            description: None,
        };
        let err = client
            .kvm_call(&session, "/kvm/v2/get/power", &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::InvalidHost(_)), "{err:?}");
        assert_eq!(session_server.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn foreign_paths_are_rejected() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&session_server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&order_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = KvmSession {
            api_host: "kvm-test.edisglobal.com".to_owned(),
            api_rdns: Some("kvm-test.edisglobal.com".to_owned()),
            kvm_id: KVM_ID.to_owned(),
            signature: SIGNATURE.to_owned(),
            valid_until: unix_now() + 3600,
            suspended: None,
            description: None,
        };
        for bad in ["/admin", "/kvm/v2/../secret", "/get/other"] {
            let err = client.kvm_call(&session, bad, &[]).await.unwrap_err();
            assert!(matches!(err, EdisError::InvalidPath(_)), "{bad}: {err:?}");
        }
        for bad in ["/other", "/kvm/v2/../secret"] {
            let err = client.order_call(bad, false, false, &[]).await.unwrap_err();
            assert!(matches!(err, EdisError::InvalidPath(_)), "{bad}: {err:?}");
        }
        assert_eq!(session_server.received_requests().await.unwrap().len(), 0);
        assert_eq!(order_server.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn api_error_field_becomes_api_error() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/power"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": "bad state",
                "code": 500,
                "message": "no such kvm"
            })))
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = client.ensure_session(KVM_ID).await.unwrap();
        let err = client
            .kvm_call(&session, "/kvm/v2/get/power", &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::Api(_)), "{err:?}");
        assert!(err.to_string().contains("no such kvm"), "{err}");
    }

    #[tokio::test]
    async fn oversized_response_is_too_large() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/all_details"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": "x".repeat(2000)
            })))
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1000);
        let session = client.ensure_session(KVM_ID).await.unwrap();
        let err = client
            .kvm_call(&session, "/kvm/v2/get/all_details", &[])
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::TooLarge { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn lg_ping_sends_query_and_parses() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/ping"))
            .and(query_param("target", "1.1.1.1"))
            .and(query_param("family", "4"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "no_reply",
                "summary": {"received": 0}
            })))
            .expect(1)
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let value = client
            .lg_call(
                Some(session_server.uri().as_str()),
                LgMethod::Get,
                "/api/v1/ping",
                &[
                    ("target".to_owned(), "1.1.1.1".to_owned()),
                    ("family".to_owned(), "4".to_owned()),
                ],
                false,
            )
            .await
            .unwrap();
        assert_eq!(value["summary"]["received"], 0);
    }

    #[tokio::test]
    async fn lg_probes_sends_json_body() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/probes"))
            .respond_with(|req: &Request| {
                let body: Value = serde_json::from_slice(&req.body).unwrap();
                assert_eq!(body["target"], "1.1.1.1", "{body}");
                assert_eq!(body["test"], "mtr", "{body}");
                // family распознан как строка из аргумента инструмента.
                assert_eq!(body["family"], "4", "{body}");
                ResponseTemplate::new(200).set_body_json(json!({"status": "ok"}))
            })
            .expect(1)
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let value = client
            .lg_call(
                Some(session_server.uri().as_str()),
                LgMethod::Post,
                "/api/v1/probes",
                &[
                    ("target".to_owned(), "1.1.1.1".to_owned()),
                    ("test".to_owned(), "mtr".to_owned()),
                    ("family".to_owned(), "4".to_owned()),
                ],
                true,
            )
            .await
            .unwrap();
        assert_eq!(value["status"], "ok");
    }

    #[tokio::test]
    async fn lg_foreign_node_rejected_without_request() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let err = client
            .lg_call(
                Some("evil.example.com"),
                LgMethod::Get,
                "/api/v1/ping",
                &[("target".to_owned(), "1.1.1.1".to_owned())],
                false,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::InvalidHost(_)), "{err:?}");
        assert_eq!(session_server.received_requests().await.unwrap().len(), 0);
    }

    #[test]
    fn only_plain_paths_are_allowed() {
        for good in [
            "/kvm/v2/get/power",
            "/get/ptr",
            "/kvm/v2/get/account-balance",
            "/api/v1/ping",
        ] {
            assert!(is_plain_path(good), "{good}");
        }
        for bad in [
            "/kvm/v2/set/poweo%6E",
            "/kvm/v2/%2e%2e/get/auth",
            "/kvm/v2/./get/auth",
            "/kvm/v2//get/power",
            "/kvm/v2/get/power/",
            "/kvm/v2/get/power;x",
            "/kvm/v2/get\\power",
            "/kvm/v2/get/pow er",
            "kvm/v2/get/power",
        ] {
            assert!(!is_plain_path(bad), "{bad}");
        }
        assert!(validate_path("/kvm/v2/get/actio%6E").is_err());
        assert!(validate_order_path("/kvm/v2/%2e%2e/x").is_err());
    }

    #[tokio::test]
    async fn kvm_upload_sends_multipart_with_file() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/upload_qcow2"))
            .respond_with(|req: &Request| {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                assert!(body.contains("name=\"signature\""), "{body}");
                assert!(body.contains("name=\"kvm_id\""), "{body}");
                assert!(body.contains("name=\"yes_purge_all_my_data\""), "{body}");
                assert!(body.contains("filename=\"disk.qcow2\""), "{body}");
                assert!(body.contains("qcow-bytes-CONTENT"), "{body}");
                assert!(body.contains("name=\"pw\""), "{body}");
                ResponseTemplate::new(200).set_body_json(json!({"status": "success"}))
            })
            .expect(1)
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = client.ensure_session(KVM_ID).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("disk.qcow2");
        std::fs::write(&file, b"qcow-bytes-CONTENT").unwrap();
        let value = client
            .kvm_upload(
                &session,
                "/kvm/v2/upload_qcow2",
                &[("pw".to_owned(), "root-pw".to_owned())],
                &file,
            )
            .await
            .unwrap();
        assert_eq!(value["status"], "success");
    }

    /// Путь, который перестал быть каноническим (символическая ссылка вместо файла), —
    /// отказ до отправки.
    #[cfg(unix)]
    #[tokio::test]
    async fn kvm_upload_rejects_a_swapped_path() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        mount_auth(
            &session_server,
            auth_body(3600, session_server.uri().as_str()),
            1,
        )
        .await;
        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let session = client.ensure_session(KVM_ID).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside = root.join("outside.qcow2");
        std::fs::write(&outside, b"secret").unwrap();
        let link = root.join("disk.qcow2");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let err = client
            .kvm_upload(&session, "/kvm/v2/upload_qcow2", &[], &link)
            .await
            .unwrap_err();
        assert!(matches!(err, EdisError::LocalFileChanged(_)), "{err}");
        let uploads = session_server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == "/kvm/v2/upload_qcow2")
            .count();
        assert_eq!(uploads, 0);
    }

    #[tokio::test]
    async fn order_ip_change_sends_multipart() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/kvm/v2/add/standard_ip_change"))
            .respond_with(|req: &Request| {
                let body = String::from_utf8_lossy(&req.body).into_owned();
                assert!(body.contains("name=\"email\""), "{body}");
                assert!(body.contains("name=\"pw\""), "{body}");
                assert!(body.contains("name=\"order\""), "{body}");
                assert!(body.contains("oldip"), "{body}");
                assert!(!req.url.as_str().contains("oldip"), "{}", req.url);
                ResponseTemplate::new(200).set_body_json(json!({"status": "success"}))
            })
            .expect(1)
            .mount(&order_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let value = client
            .order_call(
                "/kvm/v2/add/standard_ip_change",
                false,
                true,
                &[(
                    "order".to_owned(),
                    r#"{"oldip":"198.51.100.1","serviceid":123456}"#.to_owned(),
                )],
            )
            .await
            .unwrap();
        assert_eq!(value["status"], "success");
    }

    #[test]
    fn session_debug_hides_signature() {
        let session = KvmSession {
            api_host: "kvm-test.edisglobal.com".to_owned(),
            api_rdns: Some("kvm-test.edisglobal.com".to_owned()),
            kvm_id: KVM_ID.to_owned(),
            signature: SIGNATURE.to_owned(),
            valid_until: unix_now() + 3600,
            suspended: None,
            description: None,
        };
        let debug = format!("{session:?}");
        assert!(!debug.contains(SIGNATURE), "{debug}");
    }

    #[tokio::test]
    async fn client_debug_does_not_show_secrets() {
        let client = client_with_store_at(
            &MockServer::start().await,
            &MockServer::start().await,
            Arc::new(InMemoryStore::new()),
        );
        let debug = format!("{client:?}");
        assert!(!debug.contains("password"), "{debug}");
        assert!(!debug.contains("store"), "{debug}");
        assert!(!debug.contains("sessions"), "{debug}");
    }

    #[test]
    fn parse_sessions_needs_data_object() {
        // Без data — аккаунт без VPS, отдельная ветка ошибки.
        assert!(matches!(
            parse_sessions(&json!({"status": "success"})),
            Err(AuthParse::NoVps)
        ));
        let sessions = parse_sessions(&auth_body(3600, "kvm-test.edisglobal.com"))
            .expect("корректный ответ auth");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].kvm_id, KVM_ID);
        assert_eq!(sessions[0].api_host, "kvm-test.edisglobal.com");
    }

    #[test]
    fn empty_data_means_no_vps() {
        for body in [
            json!({"status": "success", "data": {}}),
            json!({"status": "success", "data": []}),
            json!({"status": "success", "data": null}),
        ] {
            assert!(
                matches!(parse_sessions(&body), Err(AuthParse::NoVps)),
                "{body}"
            );
        }
        // Неожиданная форма data — ошибка разбора с типом значения.
        assert!(matches!(
            parse_sessions(&json!({"status": "success", "data": "oops"})),
            Err(AuthParse::Malformed(_))
        ));
    }

    #[tokio::test]
    async fn auth_without_vps_is_no_vps_error() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        // Аккаунт без VPS: успех без данных (наблюдено на живой приёмке).
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/auth"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "success"})))
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let err = client.refresh_sessions().await.unwrap_err();
        assert!(matches!(err, EdisError::NoVps), "{err:?}");
        assert!(err.to_string().contains("no active VPS"), "{err}");
    }

    #[tokio::test]
    async fn auth_status_error_shows_message() {
        let session_server = MockServer::start().await;
        let order_server = MockServer::start().await;
        // Ошибка со статусом в теле, но без поля error: message показывается как есть.
        Mock::given(method("POST"))
            .and(path("/kvm/v2/get/auth"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "error",
                "message": "api disabled for this account"
            })))
            .mount(&session_server)
            .await;

        let client = client_at(&session_server, &order_server, 1024 * 1024);
        let err = client.refresh_sessions().await.unwrap_err();
        assert!(matches!(err, EdisError::Api(_)), "{err:?}");
        assert!(err.to_string().contains("api disabled"), "{err}");
    }

    #[test]
    fn error_message_ignores_success() {
        assert_eq!(error_message(&json!({"status": "success"})), None);
        assert_eq!(
            error_message(&json!({"error": "boom"})),
            Some("boom".to_owned())
        );
        assert_eq!(
            error_message(&json!({"error": {"code": 5, "message": "msg"}})),
            Some("msg".to_owned())
        );
        // Поле error: null не ошибка.
        assert_eq!(error_message(&json!({"error": null})), None);
    }
}

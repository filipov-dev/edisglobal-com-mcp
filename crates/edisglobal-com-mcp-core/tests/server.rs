//! Сервер целиком против заглушки EDIS: уровни доступа, старые имена, `confirm`, `jq`,
//! вырезание учётных данных, `save_to` и `api_request`. Данные вымышленные.

use std::sync::Arc;

use edisglobal_com_api::credentials::{CredentialStore, EdisCredentials, InMemoryStore};
use edisglobal_com_api::spec::{AUTH_PATH, AccessLevel};
use edisglobal_com_api::{DEFAULT_MAX_RESPONSE_BYTES, EdisClient};
use edisglobal_com_mcp_core::{EdisServer, FilePolicy, JqRunner, ServerOptions};
use rmcp::model::{CallToolResult, JsonObject};
use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const EMAIL: &str = "tester@example.com";
const PASSWORD: &str = "test-password-LEAKCHECK-9";
const SIGNATURE: &str = "test-signature-LEAKCHECK-9";
const KVM_ID: &str = "kvm_100001_100001";

fn server(api: &MockServer, max_access: AccessLevel, files: FilePolicy) -> EdisServer {
    let store = Arc::new(InMemoryStore::new());
    store
        .save("default", &EdisCredentials::new(EMAIL, PASSWORD))
        .unwrap();
    // Заглушка живёт на 127.0.0.1: тестовый суффикс kvm-хостов.
    let client = EdisClient::with_kvm_suffix(
        api.uri().parse().unwrap(),
        api.uri().parse().unwrap(),
        store,
        "default".to_owned(),
        DEFAULT_MAX_RESPONSE_BYTES,
        "127.0.0.1",
    )
    .unwrap();
    let options = ServerOptions {
        max_access,
        jq: JqRunner::in_process(),
        profile: Some("default".into()),
        ..ServerOptions::default()
    };
    EdisServer::new(client, options, files).unwrap()
}

/// Вход с одной VPS; kvm-запросы идут в ту же заглушку.
async fn mount_auth(api: &MockServer) {
    let valid_until = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    Mock::given(method("POST"))
        .and(path(AUTH_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {KVM_ID: {
                "api_host": api.uri(),
                "kvm_id": KVM_ID,
                "signature": SIGNATURE,
                "valid_until": valid_until,
                "suspended": "n",
                "description": "test-vps"
            }}
        })))
        .mount(api)
        .await;
}

async fn mount_balance(api: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/kvm/v2/get/account-balance"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {"balance": "12.50", "currency": "EUR", "pw": PASSWORD, "echo": PASSWORD}
        })))
        .mount(api)
        .await;
}

fn args(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_error(result: &CallToolResult) -> bool {
    result.is_error == Some(true)
}

#[tokio::test]
async fn read_tools_filter_and_redact() {
    let api = MockServer::start().await;
    mount_balance(&api).await;
    let server = server(&api, AccessLevel::Read, FilePolicy::disabled());

    let result = server
        .call("order_balance", JsonObject::new())
        .await
        .unwrap();
    let out = text(&result);
    assert!(!is_error(&result), "{out}");
    assert!(out.contains("12.50"), "{out}");
    assert!(out.contains("[redacted]"), "{out}");
    assert!(!out.contains(PASSWORD) && !out.contains(EMAIL), "{out}");

    let result = server
        .call("order_balance", args(json!({"jq": ".data.balance"})))
        .await
        .unwrap();
    assert!(text(&result).starts_with("\"12.50\""), "{}", text(&result));

    // Учётные данные ушли в форму, а не в query.
    let requests = api.received_requests().await.unwrap();
    assert!(requests.iter().all(|r| r.url.query().is_none()));
}

#[tokio::test]
async fn kvm_tools_open_a_session_and_hide_the_signature() {
    let api = MockServer::start().await;
    mount_auth(&api).await;
    Mock::given(method("POST"))
        .and(path("/kvm/v2/get/power"))
        .and(body_string_contains("kvm_id="))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "data": {"power": "on", "signature": SIGNATURE}
        })))
        .mount(&api)
        .await;
    let server = server(&api, AccessLevel::Read, FilePolicy::disabled());
    let result = server
        .call("kvm_power_state", args(json!({"kvm_id": KVM_ID})))
        .await
        .unwrap();
    let out = text(&result);
    assert!(!is_error(&result), "{out}");
    assert!(out.contains("\"on\""), "{out}");
    assert!(!out.contains(SIGNATURE), "{out}");

    // Старое имя объясняет новое.
    let result = server
        .call("kvm-power-state", args(json!({"kvm_id": KVM_ID})))
        .await
        .unwrap();
    assert!(is_error(&result));
    assert!(
        text(&result).contains("renamed to `kvm_power_state`"),
        "{}",
        text(&result)
    );
}

#[tokio::test]
async fn access_level_and_confirm_guard_changes() {
    let api = MockServer::start().await;
    mount_auth(&api).await;
    let read = server(&api, AccessLevel::Read, FilePolicy::disabled());
    assert!(read.registry().get("kvm_power_on").is_none());
    let result = read
        .call("kvm_power_on", args(json!({"kvm_id": KVM_ID})))
        .await
        .unwrap();
    assert!(is_error(&result));
    assert!(
        text(&result).contains("`write` access"),
        "{}",
        text(&result)
    );

    let destructive = server(&api, AccessLevel::Destructive, FilePolicy::disabled());
    let result = destructive
        .call("hooks_delete", args(json!({"kvm_id": KVM_ID, "id": "7"})))
        .await
        .unwrap();
    assert!(is_error(&result));
    assert!(text(&result).contains("confirm"), "{}", text(&result));
    // Ни одного запроса: ни входа, ни удаления.
    assert!(api.received_requests().await.unwrap().is_empty());

    let result = destructive
        .call("order_balance", args(json!({"unexpected": 1})))
        .await
        .unwrap();
    assert!(is_error(&result));
    assert!(text(&result).contains("unexpected"), "{}", text(&result));
}

#[tokio::test]
async fn save_to_writes_a_new_file_only() {
    let api = MockServer::start().await;
    mount_balance(&api).await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let files = FilePolicy::new(std::slice::from_ref(&root)).unwrap();
    let server = server(&api, AccessLevel::Read, files);
    let target = root.join("balance.json");
    let target_arg = target.to_str().unwrap();

    let result = server
        .call(
            "order_balance",
            args(json!({"save_to": target_arg, "jq": ".data"})),
        )
        .await
        .unwrap();
    assert!(!is_error(&result), "{}", text(&result));
    let saved = std::fs::read_to_string(&target).unwrap();
    assert!(saved.contains("12.50"), "{saved}");
    assert!(!saved.contains(PASSWORD), "{saved}");

    let result = server
        .call("order_balance", args(json!({"save_to": target_arg})))
        .await
        .unwrap();
    assert!(is_error(&result), "{}", text(&result));

    // Вне разрешённых каталогов — отказ до запроса.
    let result = server
        .call(
            "order_balance",
            args(json!({"save_to": "/etc/mcp-test.json"})),
        )
        .await
        .unwrap();
    assert!(is_error(&result), "{}", text(&result));
    assert!(text(&result).contains("save_to"), "{}", text(&result));
}

#[tokio::test]
async fn api_request_follows_the_access_level() {
    let api = MockServer::start().await;
    mount_balance(&api).await;
    let read = server(&api, AccessLevel::Read, FilePolicy::disabled());
    let result = read
        .call(
            "api_request",
            args(json!({"api": "order", "path": "/kvm/v2/get/account-balance", "jq": ".data.currency"})),
        )
        .await
        .unwrap();
    assert!(!is_error(&result), "{}", text(&result));
    assert!(text(&result).contains("EUR"), "{}", text(&result));

    for (call, expected) in [
        // Путь вне снимка считается разрушительным.
        (
            json!({"api": "order", "path": "/kvm/v2/set/unknown"}),
            "destructive",
        ),
        // Изменение при доступе только на чтение.
        (
            json!({"api": "kvm", "kvm_id": KVM_ID, "path": "/kvm/v2/set/poweron"}),
            "write",
        ),
        // Вход — только у сервера.
        (
            json!({"api": "kvm", "kvm_id": KVM_ID, "path": AUTH_PATH}),
            "auth",
        ),
    ] {
        let result = read.call("api_request", args(call.clone())).await.unwrap();
        assert!(is_error(&result), "{call}");
        assert!(
            text(&result).contains(expected),
            "{call}: {}",
            text(&result)
        );
    }

    let destructive = server(&api, AccessLevel::Destructive, FilePolicy::disabled());
    let result = destructive
        .call(
            "api_request",
            args(json!({"api": "order", "path": "/kvm/v2/set/unknown"})),
        )
        .await
        .unwrap();
    assert!(is_error(&result));
    assert!(text(&result).contains("confirm"), "{}", text(&result));
    let requests = api.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "only the balance request");
}

//! Клиент кабинета EDIS Global.
//!
//! Кабинет — три сущности, описанные одним снимком спецификации:
//! - `session` — сервер аутентификации (`session.edisglobal.com`): auth-запрос
//!   выдаёт на каждый KVM VPS сессию (`api_host`, `signature`, `valid_until`);
//!   обёрнут в [`EdisClient::refresh_sessions`] и [`EdisClient::ensure_session`];
//! - `kvm` — Management API: питание, ISO, переустановка, трафик-пул, VNC, PTR,
//!   webhooks ([`EdisClient::kvm_call`], хост — `api_host` из ответа auth);
//! - `order` — Order API: каталог тарифов и локаций, баланс, заказы
//!   ([`EdisClient::order_call`], email и пароль клиент добавляет сам);
//! - `credentials` — учётные данные и системное хранилище по профилям;
//! - `spec` — снимок спецификации и генератор: функции всех сущностей описаны
//!   каталогом `spec/catalog.json`, превращение их в MCP-инструменты задано
//!   дополнением `spec/overlay.json`; правила ведения — `spec/README.md`;
//! - `generated` — операции, собранные `build.rs` из снимка.

pub mod client;
pub mod credentials;
pub mod error;
pub mod spec;

pub use client::{
    DEFAULT_KVM_SUFFIX, DEFAULT_LG_NODE, DEFAULT_MAX_RESPONSE_BYTES, EdisClient, KvmSession,
    LgMethod,
};
pub use credentials::{
    CredentialError, CredentialStore, EdisCredentials, InMemoryStore, KEYRING_SERVICE, KeyringStore,
};
pub use error::EdisError;

/// Данные снимка спецификации, собранные при сборке.
///
/// `build.rs` проверяет снимок и кладёт его сырые строки (`CATALOG_JSON`,
/// `OVERLAY_JSON`) в `$OUT_DIR/operations.rs`; этот модуль подключает их и
/// превращает в операции MCP-инструментов.
pub mod generated {
    use std::sync::Arc;

    use crate::spec::{AccessLevel, FuncDef, OperationSpec, parse_catalog, parse_overlay};

    include!(concat!(env!("OUT_DIR"), "/operations.rs"));

    /// Операции, превращаемые в MCP-инструменты: спецификация операции и её
    /// функция каталога. Операции идут в порядке файла-дополнения; внутренние
    /// операции (`access = internal`) не включаются.
    ///
    /// Снимок проверен сборкой, поэтому каждая операция ссылается на функцию
    /// каталога; операция без функции пропускается, чтобы контракт не нарушался
    /// даже при ошибке сборки.
    pub fn operations() -> Vec<(OperationSpec, Arc<FuncDef>)> {
        let catalog = parse_catalog(CATALOG_JSON);
        let overlay = parse_overlay(OVERLAY_JSON);
        overlay
            .operations
            .into_iter()
            .filter(|operation| operation.access != AccessLevel::Internal)
            .filter_map(|operation| {
                let func = catalog
                    .funcs
                    .iter()
                    .find(|func| func.name == operation.func)?
                    .clone();
                Some((operation, Arc::new(func)))
            })
            .collect()
    }
}

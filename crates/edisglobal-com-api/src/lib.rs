//! Клиент кабинета EDIS Global.
//!
//! Кабинет — четыре сущности, описанные одним снимком спецификации:
//! - `session` — сервер аутентификации (`session.edisglobal.com`): auth-запрос
//!   выдаёт на каждый KVM VPS сессию (`api_host`, `signature`, `valid_until`);
//!   обёрнут в [`EdisClient::refresh_sessions`] и [`EdisClient::ensure_session`];
//! - `kvm` — Management API: питание, ISO, переустановка, трафик-пул, VNC, PTR,
//!   webhooks ([`EdisClient::kvm_call`], хост — `api_host` из ответа auth);
//! - `order` — Order API: каталог тарифов и локаций, баланс, заказы
//!   ([`EdisClient::order_call`], email и пароль клиент добавляет сам);
//! - `looking-glass` — публичный Looking Glass ([`EdisClient::lg_call`]).
//!
//! Модули: `client` — исполнитель запросов, `credentials` — учётные данные и системное
//! хранилище по профилям, `spec` — снимок спецификации (таблицы, сгенерированные
//! `build.rs` из `spec/catalog.json` и `spec/overlay.json`; правила ведения —
//! `spec/README.md`).

pub mod client;
pub mod credentials;
pub mod error;
pub mod spec;

pub use client::{
    DEFAULT_KVM_SUFFIX, DEFAULT_LG_NODE, DEFAULT_MAX_RESPONSE_BYTES, EdisClient, KvmSession,
    LgMethod, SCRUBBED, is_plain_path,
};
pub use credentials::{
    CredentialError, CredentialStore, EdisCredentials, InMemoryStore, KEYRING_SERVICE, KeyringStore,
};
pub use error::EdisError;
pub use spec::{AccessLevel, Api, OperationDef};

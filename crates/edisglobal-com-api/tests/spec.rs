//! Проверки снимка спецификации через сгенерированные таблицы.
//!
//! Состав и атрибуты операций снимка фиксируются здесь: от них зависят MCP-инструменты и
//! модель доступа. Ссылки операций на функции каталога и наборы дополнительно проверяет
//! сборка (`build.rs`).

use edisglobal_com_api::spec::{AccessLevel, Api, ParamKind, find, operations, toolsets};

/// Аутентификация — внутренняя операция: в MCP-инструменты не превращается.
#[test]
fn auth_is_not_an_operation() {
    assert!(!operations().is_empty());
    assert!(operations().iter().all(|op| op.func != "auth"));
    assert!(operations().iter().all(|op| op.api != Api::Session));
}

/// У каждой операции непустое описание и известный набор.
#[test]
fn every_operation_has_summary_and_toolset() {
    for op in operations() {
        assert!(!op.summary.trim().is_empty(), "{}", op.tool_name);
        assert!(
            toolsets().iter().any(|toolset| toolset.slug == op.toolset),
            "{}",
            op.tool_name
        );
    }
}

/// Разрушающие и денежные операции требуют подтверждения, и наоборот: подтверждение есть
/// только у операций уровня destructive.
#[test]
fn destructive_operations_require_confirm() {
    for name in [
        "kvm_reinstall",
        "kvm_replace_disk",
        "ptr_delete",
        "hooks_delete",
        "order_create",
        "order_upgrade",
        "order_cancel",
        "order_ip_change",
    ] {
        let op = find(name).unwrap_or_else(|| panic!("нет операции {name}"));
        assert_eq!(op.access, AccessLevel::Destructive, "{name}");
        assert!(op.confirm, "{name}");
    }
    for op in operations() {
        if op.confirm {
            assert_eq!(op.access, AccessLevel::Destructive, "{}", op.tool_name);
        }
    }
}

/// kvm-функции несут `kvm_id`, Looking Glass — только чтение, файл — только у замены диска.
#[test]
fn entity_conventions() {
    for op in operations() {
        match op.api {
            Api::Kvm => assert!(
                op.param("kvm_id").is_some_and(|param| param.required),
                "{}",
                op.tool_name
            ),
            Api::LookingGlass => assert_eq!(op.access, AccessLevel::Read, "{}", op.tool_name),
            Api::Order | Api::Session => {}
        }
        let files: Vec<&str> = op
            .params
            .iter()
            .filter(|param| param.kind == ParamKind::File)
            .map(|param| param.name)
            .collect();
        if op.tool_name == "kvm_replace_disk" {
            assert_eq!(files, ["file"]);
        } else {
            assert!(files.is_empty(), "{}", op.tool_name);
        }
    }
}

/// Прежние имена инструментов (с дефисом) однозначно переводятся в новые.
#[test]
fn legacy_names_are_unique() {
    let mut legacy: Vec<&str> = operations().iter().map(|op| op.legacy_name).collect();
    legacy.sort_unstable();
    legacy.dedup();
    assert_eq!(legacy.len(), operations().len());
    assert_eq!(operations().len(), 54);
}

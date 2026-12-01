//! Проверки снимка спецификации через сгенерированные операции.
//!
//! Состав и атрибуты операций снимка фиксируются здесь: от них зависит реестр
//! MCP-инструментов и модель доступа. Ссылки операций на функции каталога и
//! наборы инструментов дополнительно проверяет сборка (`build.rs`).

use edisglobal_com_api::generated::operations;
use edisglobal_com_api::spec::{Api, load_catalog, load_overlay};

/// Аутентификация — внутренняя операция: в MCP-инструменты не превращается.
#[test]
fn auth_is_not_an_operation() {
    let operations = operations();
    assert!(!operations.is_empty());
    assert!(
        operations
            .iter()
            .all(|(operation, _)| operation.func != "auth"),
        "auth не должен становиться MCP-инструментом"
    );
}

/// У каждой операции непустое описание — оно становится описанием MCP-инструмента.
#[test]
fn every_operation_has_summary() {
    for (operation, _) in operations() {
        assert!(
            !operation.summary.trim().is_empty(),
            "пустое summary у операции {}",
            operation.func
        );
    }
}

/// Разрушающие операции переустановки, PTR и webhook, а также денежные
/// операции заказа требуют подтверждения.
#[test]
fn destructive_operations_require_confirm() {
    let operations = operations();
    for func in [
        "kvm.reinstall",
        "ptr.delete",
        "hooks.delete",
        "order.create",
        "order.upgrade",
        "order.cancel",
    ] {
        let (operation, _) = operations
            .iter()
            .find(|(operation, _)| operation.func == func)
            .unwrap_or_else(|| panic!("операции {func} нет среди операций"));
        assert!(
            operation.confirm,
            "операция {func} должна требовать confirm: true"
        );
    }
}

/// Внутренние операции не попадают в инструменты: auth — служебная функция
/// сущности session.
#[test]
fn internal_funcs_are_not_operations() {
    assert!(
        operations()
            .iter()
            .all(|(operation, _)| operation.func != "auth"),
        "auth не должен становиться MCP-инструментом"
    );
}

/// kvm-функции идут в сущность kvm и несут обязательный kvm_id — он нужен
/// клиенту для открытия сессии; пути — только /kvm/v2/... и PTR-троица.
#[test]
fn kvm_operations_carry_kvm_id_and_known_paths() {
    for (operation, func) in operations() {
        if !operation.func.starts_with("kvm.") && !operation.func.starts_with("ptr.") {
            continue;
        }
        assert_eq!(func.api, Api::Kvm, "{}", operation.func);
        assert!(
            func.param("kvm_id").is_some_and(|param| param.required),
            "у {} нет обязательного kvm_id",
            operation.func
        );
        assert!(
            func.path.starts_with("/kvm/v2/")
                || matches!(func.path.as_str(), "/get/ptr" | "/set/ptr" | "/del/ptr"),
            "недопустимый путь {} у {}",
            func.path,
            operation.func
        );
    }
}

/// Снимок EDIS: у кабинета (session/kvm/order) все функции — POST;
/// JSON-тело у order.services, order.upgrade и lg.probes, kvm — всегда форма.
#[test]
fn methods_and_json_flags_match_edis() {
    let catalog = load_catalog();
    for func in &catalog.funcs {
        if func.api != Api::LookingGlass {
            assert_eq!(
                func.method, "POST",
                "{}: у кабинета все функции POST",
                func.name
            );
        }
        if func.json {
            assert!(
                func.api == Api::Order || func.api == Api::LookingGlass,
                "{}: json-тело есть только у order- и looking-glass-функций",
                func.name
            );
        }
    }
    let json_funcs: Vec<&str> = catalog
        .funcs
        .iter()
        .filter(|func| func.json)
        .map(|func| func.name.as_str())
        .collect();
    assert_eq!(json_funcs, ["order.services", "order.upgrade", "lg.probes"]);

    // email и пароль портала в каталоге — только у auth; у order-функций их
    // нет (креды инжектит клиент); pw у kvm.replace-disk — новый root-пароль
    // машины, не креды портала.
    for func in &catalog.funcs {
        if func.name == "auth" || func.name == "kvm.replace-disk" {
            continue;
        }
        assert!(
            func.param("email").is_none() && func.param("pw").is_none(),
            "{}: креды в схеме инструмента недопустимы",
            func.name
        );
    }
}

/// Каждая операция принадлежит существующему набору инструментов.
#[test]
fn every_operation_references_existing_toolset() {
    let overlay = load_overlay();
    let slugs: Vec<&str> = overlay
        .toolsets
        .iter()
        .map(|toolset| toolset.slug.as_str())
        .collect();
    for (operation, _) in operations() {
        let toolset = operation
            .toolset
            .as_deref()
            .unwrap_or_else(|| panic!("у операции {} нет набора инструментов", operation.func));
        assert!(
            slugs.contains(&toolset),
            "операция {}: набора {toolset} нет в дополнении",
            operation.func
        );
    }
}

/// Состав снимка зафиксирован: 53 функции каталога (36 kvm + auth + 10 order
/// + 6 looking-glass + 2 multipart), 54 инструмента после исключения auth.
#[test]
fn snapshot_size_is_stable() {
    let catalog = load_catalog();
    assert_eq!(catalog.funcs.len(), 55, "каталог: {}", catalog.funcs.len());
    let overlay = load_overlay();
    let tool_operations = operations().len();
    assert_eq!(
        overlay.operations.len(),
        55,
        "дополнение: {}",
        overlay.operations.len()
    );
    assert_eq!(tool_operations, 54, "инструментов: {tool_operations}");
}

/// Looking Glass: публичный read-only домен — пути только /api/v1/...,
/// операции все read, у ping/port/location обязателен node.
#[test]
fn looking_glass_operations_are_read_only_public() {
    for (operation, func) in operations() {
        if !operation.func.starts_with("lg.") {
            continue;
        }
        assert_eq!(func.api, Api::LookingGlass, "{}", operation.func);
        assert_eq!(
            operation.access,
            edisglobal_com_api::spec::AccessLevel::Read,
            "{}: lg только для чтения",
            operation.func
        );
        assert!(
            func.path.starts_with("/api/v1/"),
            "{}: путь вне /api/v1/",
            func.name
        );
        if operation.func != "lg.locations" && operation.func != "lg.client" {
            assert!(
                func.param("node").is_some_and(|param| param.required),
                "у {} нет обязательного node",
                operation.func
            );
        }
    }
}

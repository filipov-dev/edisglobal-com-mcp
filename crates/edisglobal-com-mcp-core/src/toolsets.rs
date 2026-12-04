//! Наборы инструментов.
//!
//! Набор задан в файле-дополнении снимка (`spec/overlay.json`): короткий slug и описание.
//! Набор выбирается точным совпадением slug; `all` включает все наборы. Неизвестный набор —
//! ошибка запуска со списком допустимых.
//!
//! Операций у кабинета немного (несколько десятков), поэтому без выбора включены все наборы:
//! так было и до перехода на общую модель серверов, и существующие профили не меняются.

use edisglobal_com_api::spec::{find_toolset, operations, toolsets};

/// Имя, которое включает все наборы (то же, что `mcp_kit::settings::ALL_TOOLSETS`).
pub const ALL_TOOLSETS: &str = "all";

/// Набор инструментов: slug, описание и число операций в снимке.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolset {
    pub slug: &'static str,
    pub description: &'static str,
    pub operations: usize,
    /// Включается без выбора (сейчас — все наборы).
    pub default: bool,
}

/// Все наборы в порядке файла-дополнения.
pub fn available_toolsets() -> Vec<Toolset> {
    toolsets()
        .iter()
        .map(|toolset| Toolset {
            slug: toolset.slug,
            description: toolset.description,
            operations: operations()
                .iter()
                .filter(|op| op.toolset == toolset.slug)
                .count(),
            default: true,
        })
        .collect()
}

/// Наборы по умолчанию (slug).
pub fn default_toolsets() -> Vec<String> {
    available_toolsets()
        .into_iter()
        .filter(|toolset| toolset.default)
        .map(|toolset| toolset.slug.to_owned())
        .collect()
}

/// Проверяет имена наборов: пробелы по краям и пустые элементы отбрасываются, повторы
/// убираются, `all` раскрывается во все наборы. Неизвестный набор — ошибка.
pub fn normalize_toolsets<S: AsRef<str>>(names: &[S]) -> Result<Vec<String>, String> {
    let mut result: Vec<String> = Vec::new();
    for name in names {
        let name = name.as_ref().trim();
        if name.is_empty() {
            continue;
        }
        if name == ALL_TOOLSETS {
            return Ok(toolsets().iter().map(|t| t.slug.to_owned()).collect());
        }
        if find_toolset(name).is_none() {
            let list: Vec<&str> = toolsets().iter().map(|t| t.slug).collect();
            return Err(format!(
                "unknown toolset `{name}`; available toolsets: {}, or `{ALL_TOOLSETS}`",
                list.join(", ")
            ));
        }
        if !result.iter().any(|known| known == name) {
            result.push(name.to_owned());
        }
    }
    Ok(result)
}

/// Наборы, которые действуют при выборе `selected` (`None` или пусто — по умолчанию).
pub fn effective_toolsets(selected: Option<&[String]>) -> Vec<String> {
    match selected {
        Some(names) if !names.is_empty() => names.to_vec(),
        _ => default_toolsets(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operation_has_a_toolset_and_all_are_default() {
        let all = available_toolsets();
        assert_eq!(
            all.iter().map(|t| t.operations).sum::<usize>(),
            operations().len()
        );
        assert!(all.iter().all(|t| t.default && t.operations > 0));
        assert_eq!(default_toolsets().len(), toolsets().len());
    }

    #[test]
    fn normalize_validates_names() {
        assert_eq!(
            normalize_toolsets(&[" power ", "", "order", "power"]).unwrap(),
            ["power", "order"]
        );
        let err = normalize_toolsets(&["Питание"]).unwrap_err();
        assert!(err.contains("unknown toolset `Питание`"), "{err}");
        assert!(err.contains("power") && err.contains("`all`"), "{err}");
        let all = normalize_toolsets(&["power", "all"]).unwrap();
        assert_eq!(all.len(), toolsets().len());
        assert!(normalize_toolsets::<&str>(&[]).unwrap().is_empty());
    }

    #[test]
    fn effective_falls_back_to_defaults() {
        assert_eq!(effective_toolsets(None), default_toolsets());
        assert_eq!(effective_toolsets(Some(&[])), default_toolsets());
        let chosen = vec!["dns".to_owned()];
        assert_eq!(effective_toolsets(Some(&chosen)), ["dns"]);
    }
}

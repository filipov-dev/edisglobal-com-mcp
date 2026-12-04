//! `edisglobal-com-mcp toolsets` — список наборов инструментов для настроек.

use edisglobal_com_mcp_core::{Toolset, available_toolsets};

use crate::clients::EXE_STEM;

pub fn run() -> anyhow::Result<()> {
    print!("{}", render(&available_toolsets()));
    Ok(())
}

/// Таблица: slug, число инструментов, описание.
fn render(toolsets: &[Toolset]) -> String {
    let width = toolsets
        .iter()
        .map(|t| t.slug.len())
        .max()
        .unwrap_or(0)
        .max("TOOLSET".len());
    let mut out = format!("{:<width$}  TOOLS  DESCRIPTION\n", "TOOLSET");
    for t in toolsets {
        out.push_str(&format!(
            "{:<width$}  {:>5}  {}\n",
            t.slug, t.operations, t.description
        ));
    }
    out.push_str(&format!(
        "\nChoose the toolsets of a profile in `{EXE_STEM} ui`; without a choice all toolsets are \
         enabled. Tools above the allowed access level stay hidden regardless of toolsets.\n"
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_all_toolsets() {
        let text = render(&available_toolsets());
        assert!(text.starts_with("TOOLSET"));
        for slug in ["power", "looking-glass", "order", "dns"] {
            assert!(text.contains(slug), "{slug}\n{text}");
        }
    }
}

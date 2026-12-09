use anyhow::Result;
use std::fs;
use std::io::Write;
use std::path::Path;

use crate::utils::replace_section;

pub fn generate_env_variables(docs_dir: &Path) -> Result<()> {
    let file_path = docs_dir.join("reference/env_variables.md");

    let mut content = vec![];

    writeln!(content, "\n| Variable | Description |\n| --- | --- |")?;
    for variable in pgls_env::VARIABLES {
        writeln!(
            content,
            "| `{}` | {} |",
            variable.name(),
            // One line with its pipes escaped, so it stays inside its table cell.
            variable
                .description()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace('|', "\\|")
        )?;
    }

    writeln!(content, "\n## Deprecated\n")?;
    writeln!(
        content,
        "The names from before the rename to Postgres Language Server still work. Use the `PGLS_*` names instead.\n"
    )?;
    writeln!(content, "| Deprecated | Use instead |\n| --- | --- |")?;
    for variable in pgls_env::VARIABLES {
        if let Some(alias) = variable.deprecated_alias() {
            writeln!(content, "| `{alias}` | `{}` |", variable.name())?;
        }
    }
    writeln!(content)?;

    let data = fs::read_to_string(&file_path)?;

    let content = String::from_utf8(content)?;
    let new_data = replace_section(&data, "ENV_VARS", &content)?;

    fs::write(file_path, new_data)?;

    Ok(())
}

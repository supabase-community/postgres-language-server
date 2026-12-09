use pgls_cli::pg_l_s_command;
use std::{fs, path::Path};

use crate::utils;

/// Option groups that bpaf repeats under every command that takes them, and the heading they get
/// in the one section that lists them instead.
const SHARED_GROUPS: [(&str, &str); 2] = [
    (
        "**Global options applied to all commands**",
        "Global options",
    ),
    (
        "**The configuration that is contained inside the configuration file.**",
        "Configuration options",
    ),
];

pub fn generate_cli_doc(docs_dir: &Path) -> anyhow::Result<()> {
    let file_path = docs_dir.join("reference/cli.md");

    let content = fs::read_to_string(&file_path)?;

    let markdown = pg_l_s_command().render_markdown("postgres-language-server");

    // bpaf writes markdown for renderers that are less strict than Python-Markdown: a list right
    // after a paragraph, `[default: …]` after a blank line, and a second `#` heading for a command
    // summary that the page's table of contents already shows. It also repeats the global and
    // configuration options under every command, which made up most of the page.
    let mut out = String::new();
    let mut shared: Vec<(&str, String)> = vec![];
    // While inside a shared group: its index in `shared`, and whether this is its first copy.
    let mut skipping: Option<(usize, bool)> = None;
    let mut in_summary = false;
    let mut lines = markdown.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("# Command summary") {
            in_summary = true;
            continue;
        }
        if line.starts_with("## ") {
            in_summary = false;
            skipping = None;
        }
        if in_summary {
            continue;
        }

        let is_group_title = line.starts_with("**")
            && !line.starts_with("**Usage**")
            && line.trim_end().ends_with("**")
            || line.trim_end().ends_with("**:**");
        if is_group_title {
            skipping = None;
            if let Some((_, heading)) = SHARED_GROUPS
                .iter()
                .find(|(title, _)| line.trim_end() == *title)
            {
                let index = shared.iter().position(|(h, _)| h == heading);
                skipping = Some(match index {
                    Some(index) => (index, false),
                    None => {
                        shared.push((heading, String::new()));
                        (shared.len() - 1, true)
                    }
                });
                let link = format!(
                    "[{}](#{})",
                    heading.to_lowercase(),
                    heading.to_lowercase().replace(' ', "-")
                );
                // A command that takes both groups links them in one sentence.
                match out.strip_suffix(".\n\n") {
                    Some(rest)
                        if rest
                            .lines()
                            .last()
                            .is_some_and(|l| l.starts_with("Takes the ")) =>
                    {
                        out.truncate(rest.len());
                        out.push_str(&format!(" and the {link}.\n\n"));
                    }
                    _ => out.push_str(&format!("Takes the {link}.\n\n")),
                }
                continue;
            }
        }

        let target = match skipping {
            // Only the first copy of a shared group is kept; the copies are identical.
            Some((index, true)) => match shared.get_mut(index) {
                Some((_, body)) => body,
                None => continue,
            },
            Some((_, false)) => continue,
            None => &mut out,
        };

        // A whitespace-only line before `[default: …]` ends the list item; drop it so the default
        // stays in the item's paragraph.
        if line.trim().is_empty()
            && lines
                .peek()
                .is_some_and(|next| next.trim_start().starts_with("[default:"))
        {
            continue;
        }
        if let Some(default) = line.trim_start().strip_prefix("[default: ") {
            let default = default.trim_end_matches(']');
            let default = default
                .strip_prefix("Some(")
                .and_then(|d| d.strip_suffix(')'))
                .unwrap_or(default);
            target.push_str(&format!("  Default: `{default}`.\n"));
            continue;
        }

        // Python-Markdown only starts a list after a blank line.
        if line.starts_with("- ") && !target.ends_with("\n\n") && !target.is_empty() {
            let last = target.trim_end_matches('\n').lines().last().unwrap_or("");
            if !last.starts_with("- ") && !last.starts_with("  ") {
                target.push('\n');
            }
        }

        // Options without a short name are padded to line up with `-h`, `--help`.
        target.push_str(&line.replace("**`    --", "**`--"));
        target.push('\n');
    }

    for (heading, body) in &shared {
        out.push_str(&format!("\n## {heading}\n{body}"));
    }

    let new_content = utils::replace_section(&content, "CLI_REF", &out)?;

    fs::write(file_path, &new_content)?;

    Ok(())
}

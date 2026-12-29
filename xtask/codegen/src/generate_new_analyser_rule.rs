use crate::project_root;
use anyhow::{Context, Result};
use bpaf::Bpaf;
use convert_case::{Case, Casing};
use pgls_diagnostics::Severity;
use pgls_env::PGLS_WEBSITE;
use std::str::FromStr;

#[derive(Debug, Clone, Bpaf)]
pub enum Category {
    /// Lint rules
    Lint,
}

impl FromStr for Category {
    type Err = &'static str;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "lint" => Ok(Self::Lint),
            _ => Err("Not supported"),
        }
    }
}

fn generate_rule_template(
    category: &Category,
    rule_name_upper_camel: &str,
    rule_name_lower_camel: &str,
    severity: Severity,
) -> String {
    let macro_name = match category {
        Category::Lint => "declare_lint_rule",
    };

    let severity_code = match severity {
        Severity::Hint => "Severity::Hint",
        Severity::Information => "Severity::Information",
        Severity::Warning => "Severity::Warning",
        Severity::Error => "Severity::Error",
        Severity::Fatal => "Severity::Fatal",
    };

    format!(
        r#"use crate::{{LinterRule, LinterRuleContext, LinterDiagnostic}};
use pgls_analyse::{{RuleSource, {macro_name}}};
use pgls_console::markup;
use pgls_diagnostics::Severity;

{macro_name}! {{
    /// Succinct description of the rule.
    ///
    /// Put context and details about the rule.
    ///
    /// Try to stay consistent with the descriptions of implemented rules.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic,ignore
    /// select 1;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// select 2;
    /// ```
    ///
    pub {rule_name_upper_camel} {{
        version: "next",
        name: "{rule_name_lower_camel}",
        severity: {severity_code},
        recommended: false,
    }}
}}

impl LinterRule for {rule_name_upper_camel} {{
    type Options = ();

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {{
        Vec::new()
    }}
}}
"#
    )
}

fn gen_sql(category_name: &str) -> String {
    format!("-- expect_only_{category_name}\n-- select 1;")
}

pub fn generate_new_analyser_rule(
    category: Category,
    rule_name: &str,
    group: &str,
    severity: Severity,
) -> Result<()> {
    let rule_name_camel = rule_name.to_case(Case::Camel);
    let crate_folder = project_root().join("crates/pgls_analyser");
    let rule_folder = match &category {
        Category::Lint => crate_folder.join(format!("src/lint/{group}")),
    };
    if !rule_folder.exists() {
        std::fs::create_dir(rule_folder.clone()).context("To create the rule folder")?;
    }

    // Generate rule code
    let code = generate_rule_template(
        &category,
        rule_name.to_case(Case::Pascal).as_str(),
        rule_name_camel.as_str(),
        severity,
    );
    let file_name = format!(
        "{}/{}.rs",
        rule_folder.display(),
        crate::to_snake_case(rule_name)
    );
    std::fs::write(file_name.clone(), code).with_context(|| format!("To write {file_name}"))?;

    let categories_path = "crates/pgls_diagnostics_categories/src/categories.rs";
    let mut categories = std::fs::read_to_string(categories_path)?;

    if !categories.contains(&format!("\"lint/{rule_name_camel}\"")) {
        let kebab_case_rule = rule_name_camel.to_case(Case::Kebab);
        // We sort rules to reduce conflicts between contributions made in parallel.
        let rule_line = match category {
            Category::Lint => format!(
                r#"    "lint/{rule_name_camel}": "{PGLS_WEBSITE}/latest/reference/rules/{kebab_case_rule}/","#
            ),
        };
        let lint_start = match category {
            Category::Lint => "define_categories! {\n",
        };
        let lint_end = match category {
            Category::Lint => "\n    // end lint rules\n",
        };
        let lint_start_index = categories
            .find(lint_start)
            .with_context(|| format!("{categories_path} has no {lint_start:?}"))?
            + lint_start.len();
        let lint_end_index = categories
            .find(lint_end)
            .with_context(|| format!("{categories_path} has no {lint_end:?}"))?;
        let lint_rule_text = categories
            .get(lint_start_index..lint_end_index)
            .with_context(|| format!("{categories_path} has the lint rules out of order"))?;
        let mut lint_rules: Vec<_> = lint_rule_text.lines().chain(Some(&rule_line[..])).collect();
        lint_rules.sort_unstable();
        let new_lint_rule_text = lint_rules.join("\n");
        categories.replace_range(lint_start_index..lint_end_index, &new_lint_rule_text);
        std::fs::write(categories_path, categories)?;
    }

    let test_group_folder = match &category {
        Category::Lint => crate_folder.join(format!("tests/specs/{group}")),
    };
    if !test_group_folder.exists() {
        std::fs::create_dir(test_group_folder.clone())
            .context("To create the test group folder")?;
    }

    let test_folder = match &category {
        Category::Lint => crate_folder.join(format!("tests/specs/{group}/{rule_name_camel}")),
    };
    if !test_folder.exists() {
        std::fs::create_dir(test_folder.clone()).context("To create the test rule folder")?;
    }

    let test_file_name = format!("{}/basic.sql", test_folder.display());
    std::fs::write(
        test_file_name.clone(),
        gen_sql(format!("lint/{rule_name_camel}").as_str()),
    )
    .with_context(|| format!("To write {test_file_name}"))?;
    Ok(())
}

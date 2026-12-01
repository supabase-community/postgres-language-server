//! The formatting of a file through the workspace compared with the file as written, for the fuzz
//! target `formatter_roundtrip` and the sweep over the grammar positions of the regression
//! statements.

#![allow(
    clippy::expect_used,
    reason = "a test should fail loudly on what it didn't expect"
)]

use pgls_configuration::PartialConfiguration;
use pgls_fs::PgLSPath;
use pgls_pretty_print::NormalizedStatements;
use pgls_templating::Template;
use pgls_text_size::TextRange;

use crate::{
    Workspace,
    features::format::PullFileFormattingParams,
    workspace::{
        OpenFileParams, ProjectKey, RegisterProjectFolderParams, UpdateSettingsParams,
        server::WorkspaceServer,
    },
};

/// Why [`TemplateFormat::changed_program`] doesn't check a text that renders to SQL that parses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UncheckedProgram {
    /// The splitter cuts the rendered text where Postgres doesn't, like before a `SET` after a
    /// `;` in a comment. The formatter then ends a statement with a `;` of its own, with or
    /// without a template; `splitter_vs_parser` checks that the two agree.
    SplitterCut,
    /// A placeholder where the analysis can't read one, like the schema of the typed literal
    /// `%s.select ''`, leaves a text that doesn't parse, which the splitter may cut at a statement
    /// keyword, like that `select`. The formatter then formats the rest on its own.
    UnreadablePlaceholder,
    /// A named parameter right after a `$` that can open a dollar quote, like psql's `$:b`, which
    /// the comparison converts to `$$1`, a dollar quote that runs to the next `$$`. Whether the
    /// host's text starts one depends on the value, which the formatter can't know: it may change
    /// what such a quote would hold, like blank lines after the statement. Only where a quote can
    /// form: the `$` doesn't continue a name, like that of `x$:b`, and a `$` after the parameter
    /// can close it.
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L287
    /// https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L333
    ParameterAfterDollar,
}

/// A workspace that formats the files of a template syntax like `format` does.
pub struct TemplateFormat {
    template: Template,
    workspace: WorkspaceServer,
    project_key: ProjectKey,
}

impl TemplateFormat {
    pub fn new(template: Template) -> Self {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .expect("a project");
        let syntax = match template {
            Template::GoPrintf => "go-printf",
            Template::RustFmt => "rust-fmt",
            Template::None => "none",
        };
        // Files of any size, for the nightly scaling check's large inputs.
        let configuration: PartialConfiguration = serde_json::from_str(&format!(
            r#"{{ "db": {{ "disableConnection": true }}, "files": {{ "maxSize": {} }}, "format": {{ "enabled": true, "lineWidth": 80 }}, "templating": {{ "syntax": "{syntax}" }} }}"#,
            u64::MAX
        ))
        .expect("a configuration");
        workspace
            .update_settings(UpdateSettingsParams {
                project_key,
                configuration,
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: None,
                replace: false,
            })
            .expect("settings");
        Self {
            template,
            workspace,
            project_key,
        }
    }

    /// The formatted text, if formatting `sql` as a file of the template, whole or only the
    /// statements in `range`, changed the program the host sends to Postgres.
    ///
    /// A text that has directives of the template and renders to SQL that parses
    /// ([`Template::render`]) is formatted like `format` formats a file of the template, and the
    /// output, rendered with the same sample values, must have the same statements
    /// ([`NormalizedStatements`]). A statement that the formatter can't restore stays as written,
    /// which renders the same. With [`Template::None`], any text that parses is checked.
    ///
    /// Where the rendered text doesn't parse but does with its named parameters converted, like
    /// `:name` of psql, the statements of the converted texts are compared, which checks that the
    /// formatter put the parameters back where they were. A text that renders to SQL that
    /// parses, but isn't checked, returns why.
    pub fn changed_program(
        &self,
        sql: &str,
        range: Option<TextRange>,
    ) -> Result<Option<String>, UncheckedProgram> {
        let preprocessed = self.template.read(sql);
        if preprocessed.is_none() && self.template != Template::None {
            return Ok(None);
        }
        let rendered = self.template.render(sql);
        let converted = NormalizedStatements::of(&rendered).is_none();
        let program = |text: &str| {
            if converted {
                pgls_lexer::convert_to_positional_params(text)
            } else {
                text.to_string()
            }
        };
        let Some(expected) = NormalizedStatements::of(&program(&rendered)) else {
            return Ok(None);
        };
        if converted {
            let lexed = pgls_lexer::lex(&rendered);
            // `ident_cont` of scan.l: a `$` after one of these continues a name.
            let continues_name =
                |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii();
            let after_dollar = (0..lexed.len()).any(|index| {
                let range = lexed.range(index);
                lexed.kind(index) == pgls_lexer::SyntaxKind::NAMED_PARAM
                    && rendered
                        .get(..usize::from(range.start()))
                        .and_then(|before| before.strip_suffix('$'))
                        .is_some_and(|before| !before.ends_with(continues_name))
                    && rendered
                        .get(usize::from(range.end())..)
                        .is_some_and(|after| after.contains('$'))
            });
            if after_dollar {
                return Err(UncheckedProgram::ParameterAfterDollar);
            }
        }
        let statements =
            pgls_query::parse(&program(&rendered)).map_or(0, |parsed| parsed.stmts().len());
        if pgls_statement_splitter::split(&rendered).ranges.len() != statements {
            return Err(UncheckedProgram::SplitterCut);
        }
        if let Some(preprocessed) = preprocessed {
            let analysed = &preprocessed.text;
            if pgls_query::parse(analysed).is_err()
                && pgls_statement_splitter::split(analysed).ranges.len() != statements
            {
                return Err(UncheckedProgram::UnreadablePlaceholder);
            }
        }
        let formatted = self.format(sql, range);
        let actual = NormalizedStatements::of(&program(&self.template.render(&formatted)));
        Ok((actual.as_ref() != Some(&expected)).then_some(formatted))
    }

    /// `sql` formatted as a file of the template, or only the statements in `range`.
    pub fn format(&self, sql: &str, range: Option<TextRange>) -> String {
        let path = PgLSPath::new("template.sql");
        // Opening the file again replaces its content.
        self.workspace
            .open_file(OpenFileParams {
                project_key: self.project_key,
                path: path.clone(),
                content: sql.to_string(),
                version: 1,
            })
            .expect("an open file");
        self.workspace
            .pull_file_formatting(PullFileFormattingParams {
                project_key: self.project_key,
                path,
                range,
            })
            .expect("formatting")
            .formatted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `$:b` is `$$1` once converted, a dollar quote to the next `$$`, so the blank lines after
    /// the statement are in it. Found by the `formatter_roundtrip` fuzz target.
    #[test]
    fn a_parameter_right_after_a_dollar_is_unchecked() {
        let format = TemplateFormat::new(Template::None);
        assert_eq!(
            format.changed_program("create function b()return $:b\n\n\n--$$", None),
            Err(UncheckedProgram::ParameterAfterDollar)
        );
        assert_eq!(format.changed_program("select :b, $1", None), Ok(None));
    }

    /// A `$` that continues a name, like that of `x$:b`, opens no quote, so the program is
    /// checked. Without a `$` after the parameter, the converted `$$1` isn't closed, and the
    /// converted program doesn't parse.
    #[test]
    fn a_parameter_after_a_dollar_that_opens_no_quote_is_checked() {
        let format = TemplateFormat::new(Template::None);
        for sql in ["select x$:b from t", "select x$:b, $$a$$"] {
            assert!(
                format.changed_program(sql, None).is_ok(),
                "{sql} isn't checked"
            );
        }
    }
}

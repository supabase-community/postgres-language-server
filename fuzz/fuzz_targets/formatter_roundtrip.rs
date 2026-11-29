//! The formatter on any text that parses as one statement: `format_statement` doesn't panic,
//! doesn't refuse because its output doesn't parse back to the same AST, and its output formats to
//! itself (`FormatResult::formats_to_itself`). The same oracle as the corpus test.
//!
//! Every input is also formatted as a file without a template, whole and in a range, through the
//! workspace like `format` does, see [`TemplateFormat::check_file`].
//!
//! An input with a `%` or a `{` is also formatted as a Go printf and a Rust fmt template, through
//! the workspace like `format` does, see [`TemplateFormat`].

#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use pgls_configuration::PartialConfiguration;
use pgls_fs::PgLSPath;
use pgls_pretty_print::{
    FormatConfig, FormatError, FormatStatementParams, NormalizedStatements, format_statement,
};
use pgls_templating::Template;
use pgls_workspace::{
    Workspace,
    features::format::PullFileFormattingParams,
    workspace::{
        OpenFileParams, ProjectKey, RegisterProjectFolderParams, UpdateSettingsParams,
        server::WorkspaceServer,
    },
};

/// Longer inputs mostly cost time; a statement's layout doesn't need them.
const INPUT_LEN_MAX: usize = 2000;

fuzz_target!(|data: &[u8]| {
    let Ok(sql) = std::str::from_utf8(data) else {
        return;
    };
    if sql.len() > INPUT_LEN_MAX {
        return;
    }
    if sql.contains(['%', '{']) {
        TemplateFormat::GO_PRINTF.check(sql);
        TemplateFormat::RUST_FMT.check(sql);
    }
    TemplateFormat::NONE.check_file(sql);
    let Some(ast) = pgls_query::parse(sql).ok().and_then(|x| x.into_root()) else {
        return;
    };
    let config = FormatConfig {
        line_width: 80,
        ..Default::default()
    };
    match format_statement(FormatStatementParams::new(&ast, sql, &config)) {
        Ok(result) => assert!(
            result.formats_to_itself(&config),
            "formatter_roundtrip: formatting isn't idempotent\n{sql}\n---\n{}",
            result.formatted
        ),
        Err(e @ (FormatError::ParseError { .. } | FormatError::BetaUnsupported { .. })) => {
            panic!("formatter_roundtrip: the output doesn't round-trip: {e}\n{sql}")
        }
        Err(_) => {}
    }
});

/// A template syntax, and the workspace that formats its files. An input that has directives of
/// the template and renders to SQL that parses (`Template::render`) is formatted like `format`
/// formats a file of the template, and the output, rendered with the same sample values, must
/// have the same statements (`NormalizedStatements`): the formatter didn't change what the host
/// sends to Postgres. A statement that it can't restore stays as written, which renders the same.
struct TemplateFormat {
    template: Template,
    workspace: &'static OnceLock<(WorkspaceServer, ProjectKey)>,
}

impl TemplateFormat {
    const GO_PRINTF: Self = Self {
        template: Template::GoPrintf,
        workspace: &GO_PRINTF_WORKSPACE,
    };
    const RUST_FMT: Self = Self {
        template: Template::RustFmt,
        workspace: &RUST_FMT_WORKSPACE,
    };
    const NONE: Self = Self {
        template: Template::None,
        workspace: &NONE_WORKSPACE,
    };

    fn check(&self, sql: &str) {
        let Some(preprocessed) = self.template.read(sql) else {
            return;
        };
        let rendered = self.template.render(sql);
        let Some(expected) = NormalizedStatements::of(&rendered) else {
            return;
        };
        // Where the splitter cuts a statement that Postgres reads as one, like before a `SET`
        // after a `;` in a comment, the formatter ends it with a `;` of its own, with or without
        // a template. `splitter_vs_parser` checks that the two agree.
        let statements = pgls_query::parse(&rendered).map_or(0, |parsed| parsed.stmts().len());
        if pgls_statement_splitter::split(&rendered).ranges.len() != statements {
            return;
        }
        // A placeholder where the analysis can't read one, like the schema of the typed literal
        // `%s.select ''`, leaves a text that doesn't parse, which the splitter may cut at a
        // statement keyword, like that `select`. The formatter then formats the rest on its own.
        let analysed = &preprocessed.text;
        if pgls_query::parse(analysed).is_err()
            && pgls_statement_splitter::split(analysed).ranges.len() != statements
        {
            return;
        }
        let formatted = self.format(sql, None);
        assert_eq!(
            NormalizedStatements::of(&self.template.render(&formatted)).as_ref(),
            Some(&expected),
            "formatter_roundtrip: formatting the {:?} template changed the program\n{sql}\n---\n{formatted}",
            self.template
        );
    }

    /// A file without directives, formatted whole and in a range that `sql` picks, has the same
    /// statements as written, if it parses, and with its named parameters, like `@name` or
    /// `:name`, converted to positional ones like the formatter reads them, if that parses.
    fn check_file(&self, sql: &str) {
        let as_written = NormalizedStatements::of(sql);
        let converted = NormalizedStatements::of(&pgls_lexer::convert_to_positional_params(sql));
        if as_written.is_none() && converted.is_none() {
            return;
        }
        // Where the splitter cuts a statement that Postgres reads as one, the formatter ends it
        // with a `;` of its own, see `check`.
        let statements = pgls_query::parse(sql)
            .or_else(|_| pgls_query::parse(&pgls_lexer::convert_to_positional_params(sql)))
            .map_or(0, |parsed| parsed.stmts().len());
        if pgls_statement_splitter::split(sql).ranges.len() != statements {
            return;
        }
        // Any range, from the bytes of the input, at character boundaries.
        let hash = sql.bytes().fold(0u64, |hash, byte| {
            hash.wrapping_mul(0x100_0000_01b3) ^ u64::from(byte)
        });
        let start = sql.floor_char_boundary((hash % (sql.len() as u64 + 1)) as usize);
        let len = ((hash >> 32) % ((sql.len() - start) as u64 + 1)) as usize;
        let end = sql.floor_char_boundary(start + len);
        let range = pgls_text_size::TextRange::new(
            pgls_text_size::TextSize::new(start as u32),
            pgls_text_size::TextSize::new(end as u32),
        );
        for range in [None, Some(range)] {
            let formatted = self.format(sql, range);
            let converted_formatted = pgls_lexer::convert_to_positional_params(&formatted);
            if let Some(expected) = &as_written {
                assert_eq!(
                    NormalizedStatements::of(&formatted).as_ref(),
                    Some(expected),
                    "formatter_roundtrip: formatting the file {range:?} changed its statements\n{sql}\n---\n{formatted}"
                );
            }
            if let Some(expected) = &converted {
                assert_eq!(
                    NormalizedStatements::of(&converted_formatted).as_ref(),
                    Some(expected),
                    "formatter_roundtrip: formatting the file {range:?} changed its statements with named parameters\n{sql}\n---\n{formatted}"
                );
            }
        }
    }

    /// `sql` formatted as a file of the template, or only the statements in `range`.
    fn format(&self, sql: &str, range: Option<pgls_text_size::TextRange>) -> String {
        let (workspace, project_key) = self.workspace.get_or_init(|| {
            let workspace = WorkspaceServer::new();
            let project_key = workspace
                .register_project_folder(RegisterProjectFolderParams {
                    path: None,
                    real_path: None,
                })
                .expect("a project");
            let syntax = match self.template {
                Template::GoPrintf => "go-printf",
                Template::RustFmt => "rust-fmt",
                Template::None => "none",
            };
            let configuration: PartialConfiguration = serde_json::from_str(&format!(
                r#"{{ "db": {{ "disableConnection": true }}, "format": {{ "enabled": true, "lineWidth": 80 }}, "templating": {{ "syntax": "{syntax}" }} }}"#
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
            (workspace, project_key)
        });
        let path = PgLSPath::new("template.sql");
        // Opening the file again replaces its content.
        workspace
            .open_file(OpenFileParams {
                project_key: *project_key,
                path: path.clone(),
                content: sql.to_string(),
                version: 1,
            })
            .expect("an open file");
        workspace
            .pull_file_formatting(PullFileFormattingParams {
                project_key: *project_key,
                path,
                range,
            })
            .expect("formatting")
            .formatted
    }
}

static GO_PRINTF_WORKSPACE: OnceLock<(WorkspaceServer, ProjectKey)> = OnceLock::new();
static RUST_FMT_WORKSPACE: OnceLock<(WorkspaceServer, ProjectKey)> = OnceLock::new();
static NONE_WORKSPACE: OnceLock<(WorkspaceServer, ProjectKey)> = OnceLock::new();

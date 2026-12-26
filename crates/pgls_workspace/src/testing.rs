//! The formatting of a file through the workspace compared with the file as written, for the fuzz
//! target `formatter_roundtrip` and the sweep over the grammar positions of the regression
//! statements, and random files of what psql reads ([`psql_file`]).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test should fail loudly on what it didn't expect"
)]

use pgls_configuration::PartialConfiguration;
use pgls_fs::PgLSPath;
use pgls_pretty_print::NormalizedStatements;
pub use pgls_templating::Template;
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
    /// A named parameter right after a `$`, like psql's `$:b`, which the comparison converts to
    /// `$$1`, a dollar quote that runs to the next `$$`. Whether the host's text starts one
    /// depends on the value, which the formatter can't know: it may change what such a quote
    /// would hold, like blank lines after the statement.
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
    /// formatter put the parameters back where they were, and so are the parameters that
    /// libpg_query reads as typed literals, like `at :x`. A text that renders to SQL that parses,
    /// but isn't checked, returns why. A text that renders to SQL that doesn't parse is formatted
    /// too, so that the formatter's panics on it count, e.g. on a function whose body an edit cut
    /// with `$$` (#1735).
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
            // No program to keep, but the statements that parse are formatted, as in an editor
            // while the user types.
            self.format(sql, range);
            return Ok(None);
        };
        if converted {
            let lexed = pgls_lexer::Lexer::file(&rendered).lex();
            let after_dollar = (0..lexed.len()).any(|index| {
                lexed.kind(index) == pgls_lexer::SyntaxKind::NAMED_PARAM
                    && rendered
                        .get(..usize::from(lexed.range(index).start()))
                        .is_some_and(|before| before.ends_with('$'))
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
        let rendered_formatted = self.template.render(&formatted);
        let actual = NormalizedStatements::of(&program(&rendered_formatted));
        // libpg_query reads a named parameter after a type name, like psql's `at :x`, as the
        // typed literal `at $1`, which has the tree of `cast(:x as at)`. To psql, it is the value
        // of the variable after `at`, like an alias, so the formatter must keep it. The text is
        // converted as a whole, so a parameter written in it, like the `$1` of `sysid $1`, may
        // have the number of a named parameter of another statement: only the ones that the
        // conversion wrote are placeholders.
        let literal_placeholders = |text: &str| {
            if !converted {
                return 0;
            }
            let conversion = pgls_lexer::convert_to_positional_params_with_metadata(text);
            let written = |param: &pgls_query::protobuf::ParamRef| {
                let Ok(start) = usize::try_from(param.location) else {
                    return false;
                };
                let end = start + format!("${}", param.number).len();
                text.get(start..end) == conversion.sql.get(start..end)
            };
            pgls_query::parse(&conversion.sql).map_or(0, |parsed| {
                parsed
                    .stmts()
                    .iter()
                    .flat_map(|stmt| stmt.literal_parameters())
                    .filter(|param| conversion.replaces_value(param.number) && !written(param))
                    .count()
            })
        };
        let changed = actual.as_ref() != Some(&expected)
            || literal_placeholders(&rendered) != literal_placeholders(&rendered_formatted);
        Ok(changed.then_some(formatted))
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
                generation: None,
                project_key: self.project_key,
                path,
                range,
            })
            .expect("formatting")
            .formatted
    }
}

/// Texts for the parts of [`psql_file`], which a formatter could mistake for others.
mod psql_parts {
    pub(super) const TARGETS: &[&str] = &["t", "public.t (a, b)", "\"T;\"", "t(a)", "t /* c; */"];
    pub(super) const ENDPOINTS: &[&str] =
        &["from stdin", "FROM STDIN", "from stdout", "from\tStdin"];
    pub(super) const OPTIONS: &[&str] = &[
        "",
        " with (format csv, delimiter ';')",
        " with csv header quote ''''",
        " csv",
        " (FORMAT text, NULL 'x;')",
        " with (format csv) where a > 1",
        "  with  delimiter  '|'",
        // Doesn't parse.
        " with (formt csv,)",
    ];
    /// After the `;` of a COPY, on its line.
    pub(super) const AFTER_COPY: &[&str] = &[
        "",
        "",
        "",
        "  ",
        " -- from stdin;  ",
        " /* c */",
        " select   1;",
        " copy u from stdin;",
        " select  'a",
    ];
    pub(super) const ROWS: &[&str] = &[
        "1\tfoo",
        "",
        "  ",
        "\t",
        "select   1;",
        "SELECT   'a",
        "'",
        "\"",
        "/*",
        "*/",
        "-- x  ",
        "$$",
        "$a$ b",
        "\\N\t\\\\",
        "\\\\.",
        "\\.x",
        " \\.",
        "\\. ",
        "copy t from stdin;",
        "\\copy t from stdin",
        "(;",
        "ä😀\u{a0}\u{1}",
        "1,\"a",
        "\\.,\"b\"\r1",
    ];
    pub(super) const STATEMENTS: &[&str] = &[
        "select   1;",
        "SELECT a,b FROM t WHERE a = 1 AND b = 'x\n\n\n\n  y  ';",
        "insert into t values (E'a\\'\n\n\n;b', 'it''s\n\n\n\n');",
        "select $$a\n\n\n\n; copy t from stdin;\n\\.\n$$;",
        "select   $x$ ' \" /* -- $$ \n\n\n $x$, \"a\n\n\n b\";",
        "do $$ begin\n\n\n\n perform  1; end $$;",
        "do language plpython3u $$\nif x:\n\n\n\n    return 1  \n$$;",
        "create function f() returns int language sql as 'select   1';",
        "create function f() returns int begin atomic select   1; select case when true then 2 end; end;",
        "select 1 /* a\n\n\n\n /* b; */ \n copy t from stdin; */ ;",
        "select 1, -- it's  \n\n\n\n 2;",
        "copy t to stdout;",
        "COPY (select   1) TO STDOUT;",
        "copy t from '/f'  ;",
        "copy t from program 'cat';",
        "begin;",
        ";",
    ];
    pub(super) const BROKEN: &[&str] = &[
        "selct   a\n\n\n\n  b;",
        "create table t (\n  a int,,\n\n\n\n  b int\n);",
        "insert into t valus ('a\n\n\n\nb');",
        "select   1",
        "select (  1;",
        "copy   t frm stdin;",
        "copy t from stdin",
        ")  ;",
        "select   1 +  ;",
    ];
    pub(super) const UNCLOSED: &[&str] = &[
        "select 'a",
        "select   $a$ b",
        "/* a",
        "select \"a",
        "select ((  1",
    ];
    pub(super) const COMMENTS: &[&str] = &[
        "-- it's;  ",
        "/* ' \n\n\n\n copy t from stdin;\n\\.\n */",
        "/* a /* b\n\n\n */ $$ */",
        "--",
        "/**/",
    ];
    pub(super) const META_COMMANDS: &[&str] = &[
        "\\echo   a;  'b",
        "\\set x  'copy t from stdin;'",
        "select   1 \\gexec",
        "select   1\n\\gset",
        "\\.",
        "\\restrict  aB1",
        "\\connect  db",
        "\\i  f.sql",
    ];
}

/// A file for psql, see [`psql_file`], and what a formatter must keep of it, however broken the
/// text around it is.
#[derive(Debug, Default)]
pub struct PsqlFile {
    pub text: String,
    /// The rows after each `COPY … FROM STDIN`, without `\.`, in file order, up to the first
    /// quote or comment that nothing closes: what comes after may be in it.
    pub copy_data: Vec<String>,
    /// Without the whitespace at their end.
    pub comments: Vec<String>,
}

/// A file of what psql reads, for tests: `COPY` with its data, statements, comments and
/// meta-commands, whole and broken. Each part is read from one number, so that a property test
/// shrinks a file to the parts that fail, and the simplest part is that of `0`.
pub fn psql_file(parts: &[u64]) -> PsqlFile {
    use psql_parts::*;

    let (mut file, mut copy_data, mut comments) = (String::new(), Vec::new(), Vec::new());
    let mut is_closed = true;
    // Whether the last COPY has no `\.`: one in a later string or comment ends its data, and leaves
    // the rest of that open.
    let mut is_data = false;
    for (index, &part) in parts.iter().enumerate() {
        let mut rest = part;
        let mut choose = |options: usize| {
            let options = options as u64;
            let choice = rest % options;
            rest /= options;
            choice as usize
        };
        let kind = choose(16);
        let start = file.len();
        let line_break = ["\n", "\n", "\r\n"][choose(3)];
        let separator = choose(8);
        let ends_line = match kind {
            0..=6 => {
                let meta_command = kind == 6;
                file.push_str(if meta_command {
                    "\\copy "
                } else {
                    ["copy ", "COPY  "][choose(2)]
                });
                file.push_str(TARGETS[choose(TARGETS.len())]);
                file.push_str(["  ", " "][usize::from(meta_command)]);
                file.push_str(ENDPOINTS[choose(ENDPOINTS.len())]);
                file.push_str(OPTIONS[choose(OPTIONS.len())]);
                let mut after = "";
                if !meta_command {
                    after = AFTER_COPY[choose(AFTER_COPY.len())];
                    file.push(';');
                    file.push_str(after);
                }
                file.push_str(line_break);
                // Mostly with an end, without which the rest of the file is data.
                let end = choose(8);
                let mut rows = String::new();
                for _ in 0..choose(6) {
                    rows.push_str(ROWS[choose(ROWS.len())]);
                    rows.push_str(line_break);
                }
                file.push_str(&rows);
                if is_closed {
                    copy_data.push(rows);
                }
                is_closed &= !after.contains('\'');
                if end != 7 {
                    file.push_str("\\.");
                }
                true
            }
            7..=9 => {
                // The formatter counts the statements of functions with the same text as one body.
                let name = format!("function f{index}()");
                file.push_str(&STATEMENTS[choose(STATEMENTS.len())].replace("function f()", &name));
                false
            }
            10 | 11 => {
                let broken = BROKEN[choose(BROKEN.len())];
                file.push_str(broken);
                is_data |= broken.contains("from stdin");
                false
            }
            12 | 13 => {
                let comment = COMMENTS[choose(COMMENTS.len())];
                file.push_str(comment);
                if is_closed && !is_data {
                    comments.push(comment.trim_end().to_string());
                }
                true
            }
            14 => {
                file.push_str(META_COMMANDS[choose(META_COMMANDS.len())]);
                true
            }
            // Seldom, since it takes in the rest of the file.
            _ => {
                let unclosed = UNCLOSED.get(choose(UNCLOSED.len() * 4));
                file.push_str(unclosed.unwrap_or(&"select   2;"));
                is_closed &= unclosed.is_none_or(|text| text.contains('('));
                false
            }
        };
        if is_data && !matches!(kind, 0..=6) && file[start..].contains("\n\\.\n") {
            is_closed = false;
        }
        match separator {
            0..=2 => file.push_str(line_break),
            3 => file.push_str(&line_break.repeat(4)),
            4 => file.push_str(&format!(" \t{line_break}  {line_break}{line_break}")),
            5 => file.push_str(&format!("  {line_break}")),
            _ if ends_line => file.push_str(line_break),
            _ if file.ends_with(';') && separator == 7 => {}
            _ => file.push(' '),
        }
        if matches!(kind, 0..=6) {
            // Whitespace after the `\.` makes it a row.
            is_data = !["\n\\.\n", "\n\\.\r\n"]
                .iter()
                .any(|end| file[start..].contains(end));
        }
    }
    PsqlFile {
        text: file,
        copy_data,
        comments,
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

    /// The workspace formats PL/pgSQL bodies, so the program stays the same when the formatted body
    /// compiles to the same function, though its text differs. Found by the `formatter_roundtrip`
    /// fuzz target and the grammar positions sweep.
    #[test]
    fn a_formatted_plpgsql_body_is_the_same_program() {
        let format = TemplateFormat::new(Template::None);
        for sql in [
            "DO $$\nBEGIN\n    RETURN;\nEND $$;",
            "CREATE FUNCTION deptest_func$1() RETURNS void LANGUAGE plpgsql\n  AS $$ BEGIN END; $$;",
        ] {
            assert_ne!(format.format(sql, None), sql, "{sql}");
            assert_eq!(format.changed_program(sql, None), Ok(None), "{sql}");
        }
        // A changed body is still a changed program.
        assert_ne!(
            NormalizedStatements::of("do $$ begin perform 1; end $$"),
            NormalizedStatements::of("do $$ begin perform 2; end $$")
        );
    }

    /// libpg_query reads `at $1` as the typed literal `at '...'`, but to the host `U%d` is the
    /// alias of the column `at`, also with a `$P` after it, which only parses converted. Found by
    /// the `formatter_roundtrip` fuzz target.
    #[test]
    fn a_directive_after_a_type_name_keyword_is_not_a_typed_literal() {
        let format = TemplateFormat::new(Template::GoPrintf);
        for sql in [
            "DELETE FROM o\nRETURNING at U%d,$P",
            "select at U%s,$P",
            "select at U%d",
        ] {
            assert_eq!(format.changed_program(sql, None), Ok(None), "{sql}");
            assert_eq!(format.format(sql, None), sql, "{sql}");
        }
    }

    /// libpg_query reads `at :x` as the typed literal `at $1`, but psql writes the value of `x`
    /// there, like the alias of `at foo`. A string, `:'x'`, is a typed literal.
    #[test]
    fn a_psql_variable_after_a_type_name_is_not_a_typed_literal() {
        let format = TemplateFormat::new(Template::None);
        for sql in [
            "select at :x from t",
            "select a :x, :y from t",
            "select timestamp :x",
        ] {
            assert_eq!(format.changed_program(sql, None), Ok(None), "{sql}");
            assert_eq!(format.format(sql, None), sql, "{sql}");
        }
        assert_eq!(
            format.format("select at :'x' from t", None),
            "select cast(:'x' as at) from t;"
        );
    }

    /// A parameter written in the text after a type name, like the `$1` of `sysid $1`, is a typed
    /// literal, also when a psql variable of another statement, like `:ame`, is converted to `$1`.
    /// Found by the `formatter_roundtrip` fuzz target.
    #[test]
    fn a_written_parameter_after_a_type_name_is_a_typed_literal() {
        let format = TemplateFormat::new(Template::None);
        let sql = "select a =sysid $1;\nselect n:ame;";
        assert_eq!(
            format.format(sql, None),
            "select a = cast($1 as sysid);\nselect n:ame;"
        );
        assert_eq!(format.changed_program(sql, None), Ok(None));
    }
}

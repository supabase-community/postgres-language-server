use std::{path::PathBuf, sync::LazyLock};

use pgls_configuration::PartialConfiguration;
use pgls_fs::PgLSPath;
use proptest::prelude::*;

use super::{printer::printed_on_this_thread, *};
use crate::{
    Workspace,
    features::format::PullFileFormattingParams,
    workspace::{
        ChangeFileParams, OpenFileParams, ProjectKey, RegisterProjectFolderParams,
        UpdateSettingsParams, server::WorkspaceServer,
    },
};

/// A workspace with one open file.
struct OpenFile {
    workspace: WorkspaceServer,
    project_key: ProjectKey,
    path: PgLSPath,
    version: i32,
    /// What [`printed_on_this_thread`] was when the file was opened.
    printed_before: usize,
}

impl OpenFile {
    fn new(settings: &str, content: &str) -> Self {
        let workspace = WorkspaceServer::new();
        let project_key = workspace
            .register_project_folder(RegisterProjectFolderParams {
                path: None,
                real_path: None,
            })
            .unwrap();
        let file = Self {
            workspace,
            project_key,
            path: PgLSPath::new("test.sql"),
            version: 1,
            printed_before: printed_on_this_thread(),
        };
        file.configure(settings);
        file.workspace
            .open_file(OpenFileParams {
                project_key,
                path: file.path.clone(),
                content: content.to_string(),
                version: 1,
            })
            .unwrap();
        file
    }

    /// Replaces the settings with `settings`, the members of the configuration.
    fn configure(&self, settings: &str) {
        let configuration: PartialConfiguration = serde_json::from_str(&format!(
            r#"{{ "db": {{ "disableConnection": true }}, {settings} }}"#
        ))
        .unwrap();
        self.workspace
            .update_settings(UpdateSettingsParams {
                project_key: self.project_key,
                configuration,
                gitignore_matches: vec![],
                vcs_base_path: None,
                workspace_directory: None,
                replace: true,
            })
            .unwrap();
    }

    fn change(&mut self, content: &str) {
        self.version += 1;
        self.workspace
            .change_file(ChangeFileParams {
                project_key: self.project_key,
                path: self.path.clone(),
                content: content.to_string(),
                version: self.version,
            })
            .unwrap();
    }

    fn format(&self, range: Option<TextRange>) -> PullFormattingResult {
        self.workspace
            .pull_file_formatting(PullFileFormattingParams {
                generation: None,
                project_key: self.project_key,
                path: self.path.clone(),
                range,
            })
            .unwrap()
    }

    /// How many statements were printed since the file was opened.
    fn printed(&self) -> usize {
        printed_on_this_thread() - self.printed_before
    }
}

const DEFAULT: &str = r#""format": { "enabled": true }"#;

#[test]
fn only_statements_that_are_not_known_to_be_formatted_are_printed() {
    let content = "select 1;\n\ncreate table t (a int);\n\nselect 2;\n";
    let mut file = OpenFile::new(DEFAULT, content);
    assert_eq!(file.format(None).formatted, content);
    assert_eq!(file.printed(), 3);
    file.format(None);
    assert_eq!(file.printed(), 3);

    // An edit prints the statement it changed, until it is saved formatted.
    file.change(&content.replace("select 2", "SELECT  3"));
    let formatted = file.format(None).formatted;
    assert_eq!(formatted, content.replace("select 2", "select 3"));
    assert_eq!(file.printed(), 4);
    file.change(&formatted);
    assert_eq!(file.format(None).formatted, formatted);
    assert_eq!(file.printed(), 5);
    file.format(None);
    assert_eq!(file.printed(), 5);

    // Other settings than those of the formatter keep what is known, the formatter's don't,
    // also when they change back.
    file.configure(&format!(r#"{DEFAULT}, "linter": {{ "enabled": false }}"#));
    file.format(None);
    assert_eq!(file.printed(), 5);
    file.configure(r#""format": { "enabled": true, "keywordCase": "upper" }"#);
    assert!(file.format(None).formatted.starts_with("SELECT 1;"));
    assert_eq!(file.printed(), 8);
    file.configure(DEFAULT);
    assert_eq!(file.format(None).formatted, formatted);
    assert_eq!(file.printed(), 11);
}

/// The function appears twice, and each body is formatted.
#[test]
fn the_body_of_a_repeated_function_is_formatted() {
    let function = "create or replace function f() returns int language sql as $$SELECT  1$$;\n";
    let once = OpenFile::new(DEFAULT, function).format(None).formatted;
    assert!(once.contains("select 1"), "{once}");
    let twice = OpenFile::new(DEFAULT, &function.repeat(2)).format(None);
    assert_eq!(twice.formatted, once.repeat(2));
}

/// The information is about the file, so it is reported also when every statement is known to be
/// formatted.
#[test]
fn a_rest_left_as_written_is_reported_on_every_format() {
    for content in [
        "select 1;\n\ncopy t from stdin;\n\n\n\nselect   2;\n",
        "select 1;\n\n\\copy t from stdin\n\n\n\nselect   2;\n",
    ] {
        let mut file = OpenFile::new(DEFAULT, content);
        let first = file.format(None);
        assert_eq!(first.formatted, content);
        assert_eq!(first.diagnostics.len(), 1, "{:?}", first.diagnostics);
        assert!(format!("{:?}", first.diagnostics).contains("rest of the file"));
        let printed = file.printed();
        for _ in 0..3 {
            assert_eq!(format!("{:?}", file.format(None)), format!("{first:?}"));
        }
        assert_eq!(file.printed(), printed, "every statement is known");

        // It goes with the reason, also when no statement changed.
        file.change(&format!("{content}\\.\n"));
        assert!(file.format(None).diagnostics.is_empty());
    }
}

const SETTINGS: &[&str] = &[
    DEFAULT,
    r#""format": { "enabled": true, "keywordCase": "upper" }"#,
    r#""format": { "enabled": true, "lineWidth": 30 }"#,
    r#""format": { "enabled": true, "skipFnBodies": true }"#,
    r#""format": { "enabled": true }, "templating": { "syntax": "go-printf" }"#,
    r#""format": { "enabled": true }, "templating": { "syntax": "rust-fmt" }"#,
    r#""format": { "enabled": true }, "migrations": { "tool": "goose" }"#,
    r#""format": { "enabled": true }, "migrations": { "tool": "dbmate" }"#,
    r#""format": { "enabled": true }, "files": { "maxSize": 200 }"#,
];

/// Statements that are formatted, that aren't, that can't be, and what changes how the text
/// around it is read. Few, so that the same text often appears twice.
const PARTS: &[&str] = &[
    "select 1;",
    "select a, b from t where a = 1 and b = 2;",
    "SELECT  1;",
    "select 1",
    "select 1 \\gexec",
    "\\gset",
    "selct 1;",
    "select :a, @b;",
    "select %s, '%d';",
    "select {}, '{x}';",
    "select x%c;",
    "select a %s;",
    "select ${A}, '$B';",
    "select :'a'\n' - next';",
    "create function f() returns int language sql as $$SELECT  1$$;",
    "create function f()\nreturns int\nlanguage sql\nas $$select 1$$;",
    "create function f()\nreturns int\nlanguage sql\nas $$select 1; SELECT  2$$;",
    "create function f()\nreturns int\nlanguage sql\nas $$select %s$$;",
    "create function g() returns void language plpgsql as $$BEGIN perform  1; END$$;",
    "create function g()\nreturns void\nlanguage plpgsql\nas $$\nbegin\n  perform 1;\nend\n$$;",
    "create function g()\nreturns void\nlanguage plpgsql\nas $$\nbegin\n  -- why\n  perform  1;\nend\n$$;",
    "do $$ begin perfrm 1 end $$;",
    "copy t from stdin;",
    "copy t from stdin;\n1\n\n\n2\n\\.",
    "-- a comment",
    "/* a\n\n\n\ncomment */",
    "-- +goose Up",
    "-- +goose ENVSUB ON",
    "-- +goose ENVSUB OFF",
    "-- migrate:up",
    "-- migrate:down",
];

/// Up to three statements in a row of the regression tests of the newest Postgres, with the text
/// between them, like comments and COPY data, and of the `.sql` files below the folder
/// `PGLS_FORMAT_SQL`, if set. Up to 4 KB each, so that a session stays fast.
static CHUNKS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    const CHUNK_BYTES_MAX: usize = 4 * 1024;
    const FILE_BYTES_MAX: usize = 4 * 1024 * 1024;
    let mut texts: Vec<String> = pgls_postgres_regress::versions()
        .last()
        .unwrap()
        .upstream_files()
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    let mut folders: Vec<PathBuf> = std::env::var_os("PGLS_FORMAT_SQL")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "sql") {
                texts.push(std::fs::read_to_string(path).unwrap());
            }
        }
    }
    let mut chunks = Vec::new();
    for text in texts.iter().filter(|text| text.len() <= FILE_BYTES_MAX) {
        let ranges = pgls_statement_splitter::split(text).ranges;
        for (index, first) in ranges.iter().enumerate() {
            let last = ranges.get(index + index % 3).unwrap_or(first);
            let chunk = &text[first.cover(*last)];
            if chunk.len() <= CHUNK_BYTES_MAX {
                chunks.push(&*String::from(chunk).leak());
            }
        }
    }
    chunks
});

const SEPARATORS: &[&str] = &["\n", " ", "\n\n", "\n\n\n\n"];

type Part = (&'static str, &'static str);

#[derive(Debug, Clone)]
enum Step {
    Replace(prop::sample::Index, Part),
    Insert(prop::sample::Index, Part),
    Remove(prop::sample::Index),
    /// Saves the formatted text.
    Save,
    Configure(String),
    /// Formats a range, which also learns what is formatted.
    FormatRange(prop::sample::Index, prop::sample::Index),
}

fn part() -> impl Strategy<Value = Part> {
    (
        prop_oneof![
            prop::sample::select(PARTS),
            any::<prop::sample::Index>().prop_map(|index| *index.get(&CHUNKS)),
        ],
        prop::sample::select(SEPARATORS),
    )
}

/// One of [`SETTINGS`], or any formatter settings for any host and migration tool.
fn settings() -> impl Strategy<Value = String> {
    let style = (
        prop::sample::select(vec![20, 40, 80, 100, 200]),
        1..=8,
        prop::collection::vec(any::<bool>(), 12),
    );
    let hosts = (
        prop::sample::select(vec!["none", "go-printf", "rust-fmt"]),
        prop::sample::select(vec!["goose", "dbmate", "supabase"]),
    );
    let any_settings = (style, hosts).prop_map(
        |((line_width, indent_size, choices), (template, tool))| {
            let options = [
                ("indentStyle", "\"tabs\""),
                ("keywordCase", "\"upper\""),
                ("constantCase", "\"upper\""),
                ("typeCase", "\"upper\""),
                ("commaStyle", "\"leading\""),
                ("logicalOperatorPlacement", "\"leading\""),
                ("layout", "\"expanded\""),
                ("valuesRowLayout", "\"expanded\""),
                ("castStyle", "\"operator\""),
                ("clauseBodyStyle", "\"compact\""),
                ("isolateSemicolon", "true"),
                ("skipFnBodies", "true"),
            ];
            assert_eq!(options.len(), choices.len());
            let options: String = options
                .iter()
                .zip(choices)
                .filter(|(_, chosen)| *chosen)
                .map(|((name, value), _)| format!(r#", "{name}": {value}"#))
                .collect();
            format!(
                r#""format": {{ "enabled": true, "lineWidth": {line_width}, "indentSize": {indent_size}, "functionArgumentGroups": {{ "json_build_object": 2 }}{options} }}, "templating": {{ "syntax": "{template}" }}, "migrations": {{ "tool": "{tool}" }}"#
            )
        },
    );
    prop_oneof![
        prop::sample::select(SETTINGS).prop_map(String::from),
        any_settings,
    ]
}

fn step() -> impl Strategy<Value = Step> {
    let index = any::<prop::sample::Index>;
    prop_oneof![
        3 => (index(), part()).prop_map(|(at, part)| Step::Replace(at, part)),
        2 => (index(), part()).prop_map(|(at, part)| Step::Insert(at, part)),
        2 => index().prop_map(Step::Remove),
        2 => Just(Step::Save),
        2 => settings().prop_map(Step::Configure),
        1 => (index(), index()).prop_map(|(a, b)| Step::FormatRange(a, b)),
    ]
}

fn check(
    file: &OpenFile,
    settings: &str,
    content: &str,
    range: Option<TextRange>,
) -> Result<PullFormattingResult, TestCaseError> {
    let fresh = OpenFile::new(settings, content).format(range);
    // The second time, all that can be known is.
    for _ in 0..2 {
        let result = file.format(range);
        prop_assert_eq!(
            format!("{result:?}"),
            format!("{fresh:?}"),
            "{}\n{}",
            settings,
            content
        );
    }
    Ok(fresh)
}

proptest! {
    /// Formatting after edits, saves and settings changes returns what a fresh workspace
    /// does: the text, the changed statements and every diagnostic.
    #[test]
    fn formatting_an_edited_file_is_formatting_a_fresh_one(
        mut parts in prop::collection::vec(part(), 1..8),
        steps in prop::collection::vec(step(), 1..12),
    ) {
        let render = |parts: &[Part]| -> String {
            parts.iter().flat_map(|(text, separator)| [*text, *separator]).collect()
        };
        let mut settings = DEFAULT.to_string();
        let mut content = render(&parts);
        let mut file = OpenFile::new(&settings, &content);
        check(&file, &settings, &content, None)?;
        for step in steps {
            match step {
                Step::Replace(at, part) if !parts.is_empty() => {
                    let at = at.index(parts.len());
                    parts[at] = part;
                    content = render(&parts);
                    file.change(&content);
                }
                Step::Replace(_, part) => {
                    parts.push(part);
                    content = render(&parts);
                    file.change(&content);
                }
                Step::Insert(at, part) => {
                    parts.insert(at.index(parts.len() + 1), part);
                    content = render(&parts);
                    file.change(&content);
                }
                Step::Remove(at) => {
                    if !parts.is_empty() {
                        parts.remove(at.index(parts.len()));
                    }
                    content = render(&parts);
                    file.change(&content);
                }
                Step::Save => {
                    content = check(&file, &settings, &content, None)?.formatted;
                    file.change(&content);
                }
                Step::Configure(new) => {
                    settings = new;
                    file.configure(&settings);
                }
                Step::FormatRange(a, b) => {
                    let offset = |index: prop::sample::Index| {
                        TextSize::try_from(index.index(content.len() + 1)).unwrap()
                    };
                    let (a, b) = (offset(a), offset(b));
                    let range = TextRange::new(a.min(b), a.max(b));
                    check(&file, &settings, &content, Some(range))?;
                }
            }
            check(&file, &settings, &content, None)?;
        }
    }
}

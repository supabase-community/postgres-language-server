//! Formatting a file changes none of its data: COPY data, string literals, the dollar-quoted text
//! of other languages than SQL and PL/pgSQL, and comments keep their bytes, and so does a
//! statement that doesn't parse. The only exception is whitespace at the end of a `--` comment.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::sync::atomic::{AtomicUsize, Ordering};

use pgls_diagnostics::{Diagnostic, Severity};
use pgls_fs::PgLSPath;
use pgls_lexer::{Lexer, SyntaxKind};
use pgls_pretty_print::NormalizedStatements;
use pgls_text_size::{TextRange, TextSize};
use pgls_workspace::{
    Workspace,
    features::format::{PullFileFormattingParams, PullFormattingResult},
    workspace::{
        OpenFileParams, RegisterProjectFolderParams, UpdateSettingsParams, server::WorkspaceServer,
    },
};

/// Formats `text`, or its statements in `range`, with `settings` merged into the configuration.
fn format(text: &str, range: Option<TextRange>, settings: &str) -> PullFormattingResult {
    let workspace = WorkspaceServer::new();
    let project_key = workspace
        .register_project_folder(RegisterProjectFolderParams {
            path: None,
            real_path: None,
        })
        .unwrap();
    let configuration = serde_json::from_str(&format!(
        r#"{{ "db": {{ "disableConnection": true }}, "format": {{ "enabled": true }}{settings} }}"#
    ))
    .unwrap();
    workspace
        .update_settings(UpdateSettingsParams {
            project_key,
            configuration,
            gitignore_matches: vec![],
            vcs_base_path: None,
            workspace_directory: None,
            replace: false,
        })
        .unwrap();
    let path = PgLSPath::new("test.sql");
    workspace
        .open_file(OpenFileParams {
            project_key,
            path: path.clone(),
            content: text.to_string(),
            version: 1,
        })
        .unwrap();
    workspace
        .pull_file_formatting(PullFileFormattingParams {
            generation: None,
            project_key,
            path,
            range,
        })
        .unwrap()
}

/// `content` formats to `expected`, which formats to itself, with every kind of host, and as a
/// range over the whole file `content` keeps `kept`.
#[track_caller]
fn check(content: &str, expected: &str, kept: &str) {
    for settings in [
        "",
        r#", "templating": { "syntax": "go-printf" }"#,
        r#", "templating": { "syntax": "rust-fmt" }"#,
        r#", "migrations": { "tool": "goose" }"#,
        r#", "migrations": { "tool": "dbmate" }"#,
    ] {
        assert_eq!(
            format(content, None, settings).formatted,
            expected,
            "{settings}"
        );
        assert_eq!(
            format(expected, None, settings).formatted,
            expected,
            "{settings}"
        );
        let all = TextRange::up_to(TextSize::of(content));
        let ranged = format(content, Some(all), settings).formatted;
        assert!(ranged.contains(kept), "{settings}: {ranged}");
    }
}

#[test]
fn copy_data_keeps_its_blank_lines() {
    let data = "\na\n\n\n\nb  \n \n\t\n'\n\n\n/* \n\\.\n";
    check(
        &format!("COPY t FROM stdin;{data}\n\n\nSELECT   1;\n"),
        &format!("copy t from stdin;{data}\nselect 1;\n"),
        data,
    );
    // The data of a meta-command, at the start and at the end of the file.
    let copy = format!("\\copy t from stdin{data}");
    check(&format!("\n\n{copy}"), &copy, data);
    // Windows line endings are part of the data, also after the `\.`: Postgres refuses the data if
    // it isn't that of the rows.
    let data = "\r\na\r\n\r\n\r\n\r\nb\r\n\\.\r\n";
    let copy = format!("copy t from stdin;{data}");
    check(&copy, &copy, data);
    check(
        &format!("{copy}\r\n\r\n\r\nselect   1;\r\n"),
        &format!("{copy}\nselect 1;\n"),
        data,
    );
}

/// Without `\.`, psql reads the rest of the file as the data.
#[test]
fn copy_data_that_nothing_ends_stays_as_written() {
    for copy in ["copy t from stdin;", "\\copy t from stdin"] {
        let content = format!("{copy}\na\n\n\n\nb\n\n\nselect   1;\n\n\n\n");
        check(&content, &content, &content);
    }
}

/// `end;` alone is a `commit`, but not here.
#[test]
fn the_end_of_a_broken_function_stays_as_written() {
    let content = "create function f() returns int,, begin atomic select 1;\nselect 2;\nend;\n";
    check(content, content, content);
    check("begin;\nend;\n", "begin;\ncommit;\n", "");
}

/// The rows are data as soon as the text before them is corrected, so they stay as written while
/// it's broken, like in a file being edited.
#[test]
fn copy_data_after_a_broken_statement_stays_as_written() {
    let data = "\r\n1\r\n\r\n\r\n\r\nselect   1;\r\n\\.\n";
    for copy in [
        "select   1\nCOPY t from stdin;",
        "select   1 COPY t from stdin;",
        "select (  1;\nCOPY t from stdin;",
        "COPY t from stdin with (formt csv,);",
        "COPY t from stdin\nselect   1;",
    ] {
        let content = format!("{copy}{data}");
        assert_eq!(format(&content, None, "").formatted, content);
    }
}

/// psql reads the data from the next line, also in the middle of a string, whose rest comes after
/// the data.
#[test]
fn a_string_around_copy_data_stays_as_written() {
    let content = "copy t from stdin; select 'a\nit's\n\\.\nselect   1;\n\n\n\n', 2;\n";
    check(content, content, content);
}

/// With a `;`, psql would read the lines after it as data.
#[test]
fn a_copy_without_a_semicolon_gets_none() {
    for rest in ["", "\n", "\n\n\n\n", "\n-- a\n"] {
        let content = format!("copy t from stdin{rest}");
        check(&content, &content, &content);
    }
}

/// The formatter says once per file, at the COPY, that it leaves the rest as written.
#[test]
fn the_rest_of_a_file_left_as_written_is_reported() {
    let no_end = "no `\\.` line ends the data of the COPY";
    let before_data = "the COPY comes before the data of another one";
    let unclear = "makes it unclear where it ends";
    for (content, copy, reason) in [
        (
            "select 1;\ncopy t from stdin;\nselect   1;\ncopy t from stdin;\nselect   2;\n",
            "copy t from stdin;",
            no_end,
        ),
        (
            "\n\n\\copy t from stdin\nselect   1;\n",
            "\\copy t from stdin",
            no_end,
        ),
        (
            "copy t from stdin; copy u from stdin;\n1\n\\.\n2\n\\.\nselect   1;\n",
            "copy u from stdin;",
            before_data,
        ),
        (
            "select 1;\ncopy t from stdin; select 'a\nit's\n\\.\n';\n",
            "copy t from stdin;",
            unclear,
        ),
    ] {
        let diagnostics: Vec<_> = format(content, None, "")
            .diagnostics
            .into_iter()
            .filter(|diagnostic| {
                diagnostic
                    .description_text()
                    .starts_with("The rest of the file is left as written")
            })
            .collect();
        let [diagnostic] = diagnostics.as_slice() else {
            panic!("{content}: {diagnostics:?}");
        };
        assert_eq!(diagnostic.severity(), Severity::Information);
        assert!(diagnostic.description_text().contains(reason), "{content}");
        let start = content.find(copy).unwrap();
        let span = diagnostic.span().expect("a span");
        assert_eq!(usize::from(span.start()), start, "{content}");
        assert_eq!(&content[span], copy);
    }
    // Nothing is left out after a COPY with its data, or one that ends the file.
    for content in [
        "copy t from stdin;\n1\n\\.\nselect 1;\n",
        "select 1;\ncopy t from stdin;\n\n",
        "copy t from '/tmp/t';\nselect 1;\n",
    ] {
        let diagnostics = format(content, None, "").diagnostics;
        assert!(diagnostics.is_empty(), "{content}: {diagnostics:?}");
    }
}

/// psql reads the data from the line after the COPY, so no statement between them gets a line
/// break.
#[test]
fn a_statement_on_the_line_of_a_copy_stays_on_it() {
    let columns = ["a_long_column_name"; 8].join(", ");
    let content = format!("copy t from stdin; select  {columns} from t;\n1\n\n\n2\n\\.\n");
    check(&content, &content, &content);
    for second in ["copy u from stdin;", "\\copy u from stdin"] {
        let content = format!("copy t from stdin; {second}\n1\n\n\n2\n\\.\n3\n\n\n4\n\\.\n");
        check(&content, &content, &content);
    }
}

#[test]
fn a_statement_that_does_not_parse_stays_as_written() {
    for statement in [
        "selct   a\n\n\n\n  b;",
        "create table t (\n  a int,,\n\n\n\n  b int\n);",
        "insert into t valus ('a\n\n\n\nb');",
        "select 'a\n\n\n\nb",
        // The line break is in the string, so the file doesn't get another one.
        "select 'a\n",
        // A `;` would make a statement of the first half.
        "select   1\n\n'",
        "select   1 /* a\n",
        "select $a$\n\n\n\nb",
    ] {
        let content = format!("select 1;\n\n{statement}");
        check(&content, &content, statement);
    }
}

#[test]
fn strings_and_comments_keep_their_blank_lines() {
    // The printer may write a dollar-quoted value as `'...'`.
    let text = "a\n\n\n\n b  \n";
    for content in [
        format!("select '{text}';\n"),
        format!("select $x${text}$x$;\n"),
        format!("select 1 /* {text}*/;\n"),
        format!("select 1;\n/* {text}*/\nselect 2;\n"),
        format!("select 1 /* {text}"),
    ] {
        assert!(
            format(&content, None, "").formatted.contains(text),
            "{text}"
        );
    }
    let body = "$$\nif x:\n\n\n\n    return 1  \n$$";
    for content in [
        format!("do language plpython3u {body};"),
        format!("create function f() returns int language plpython3u as {body};"),
    ] {
        assert!(
            format(&content, None, "").formatted.contains(body),
            "{content}"
        );
    }
}

#[test]
fn a_file_over_the_size_limit_stays_as_written() {
    let content = "\n\n\ninsert into t values ('a\n\n\n\nb');\n\n\n\nselect   1;\n\n\n";
    let settings = r#", "files": { "maxSize": 10 }"#;
    for range in [None, Some(TextRange::up_to(TextSize::of(content)))] {
        let result = format(content, range, settings);
        assert_eq!(result.original, content);
        assert_eq!(result.formatted, content);
        assert_eq!(result.diagnostics.len(), 1);
        assert!(
            result.diagnostics[0]
                .description_text()
                .contains("exceeds the configured maximum"),
            "{:?}",
            result.diagnostics
        );
    }
}

/// What formatting `text` must not change.
#[derive(Debug, PartialEq)]
struct Preserved {
    /// In file order.
    copy_data: Vec<String>,
    /// Sorted, since the printer may move a clause.
    comments: Vec<String>,
}

impl Preserved {
    fn of(text: &str) -> Self {
        let lexed = Lexer::file(text).lex();
        let texts = |kinds: &[SyntaxKind]| {
            lexed
                .tokens()
                .enumerate()
                .filter(|(_, kind)| kinds.contains(kind))
                .map(|(idx, _)| lexed.text(idx).to_string())
                .collect::<Vec<_>>()
        };
        let mut comments: Vec<_> = texts(&[SyntaxKind::COMMENT])
            .into_iter()
            .map(|comment| match comment.strip_prefix("--") {
                Some(_) => comment.trim_end().to_string(),
                None => comment,
            })
            .collect();
        comments.sort_unstable();
        Self {
            copy_data: texts(&[SyntaxKind::COPY_DATA]),
            comments,
        }
    }
}

/// `text` with three blank lines after every line of its COPY data.
fn with_blank_lines_in_copy_data(text: &str) -> String {
    let lexed = Lexer::file(text).lex();
    let mut result = String::new();
    let mut end = 0;
    for data in lexed.copy_data() {
        let (from, to) = (usize::from(data.start()), usize::from(data.end()));
        result.push_str(&text[end..from]);
        result.push_str(&text[from..to].replace('\n', "\n\n\n\n"));
        end = to;
    }
    result + &text[end..]
}

#[test]
fn formatting_the_regression_files_changes_no_data() {
    let version = pgls_postgres_regress::versions().pop().unwrap();
    let files = version.upstream_files();
    let (next, copies) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let threads_max = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let failures: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads_max)
            .map(|_| {
                scope.spawn(|| {
                    let mut failures = Vec::new();
                    while let Some((name, text)) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let text = with_blank_lines_in_copy_data(text);
                        let result = format(&text, None, "");
                        let (before, after) =
                            (Preserved::of(&text), Preserved::of(&result.formatted));
                        copies.fetch_add(before.copy_data.len(), Ordering::Relaxed);
                        if before.copy_data != after.copy_data {
                            failures.push(format!("{name}: COPY data"));
                        }
                        if before.comments != after.comments {
                            failures.push(format!("{name}: comments"));
                        }
                        // A string may be spelled in another way, like `language 'sql'`, so its
                        // value is compared. The other statements are as written. Statements
                        // with the variables of psql don't parse here.
                        for statement in &result.statements {
                            let written = NormalizedStatements::of(&statement.original);
                            if written.is_some()
                                && written != NormalizedStatements::of(&statement.formatted)
                            {
                                failures.push(format!("{name}: {}", statement.original));
                            }
                        }
                    }
                    failures
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    });
    assert!(copies.into_inner() > 50, "the files have COPY data");
    assert!(
        failures.is_empty(),
        "{}\n{}",
        failures.len(),
        failures.join("\n")
    );
}

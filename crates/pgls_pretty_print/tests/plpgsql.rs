#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

mod common;

use camino::Utf8Path;
use dir_test::{Fixture, dir_test};
use insta::{assert_snapshot, with_settings};

use pgls_pretty_print::{
    FormatConfig, FormatStatementParams, PlpgsqlRefusal, format_plpgsql_body, format_statement,
};
use pgls_query_ext::plpgsql_body::PlpgsqlBody;

/// Each fixture is one `CREATE FUNCTION` or `DO` statement, formatted at both widths with its
/// PL/pgSQL body formatted, or with the reason the body stays as written.
#[dir_test(
    dir: "$CARGO_MANIFEST_DIR/tests/data/plpgsql/",
    glob: "*.sql",
)]
fn plpgsql_bodies(fixture: Fixture<&str>) {
    let sql = fixture.content();
    let path = Utf8Path::new(fixture.path());
    let name = path.file_stem().unwrap();
    let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
    let body = PlpgsqlBody::of(&ast, sql);

    for width in [80, 100] {
        let config = FormatConfig {
            line_width: width,
            ..FormatConfig::default()
        };
        let formatted = body
            .as_ref()
            .ok_or(PlpgsqlRefusal::NotPlpgsql)
            .and_then(|body| format_plpgsql_body(&ast, body, &config));
        let output = match formatted {
            Ok(body) => {
                let mut formatted = ast.clone();
                *formatted.string_body_mut().unwrap() = format!("\n{body}\n");
                let statement =
                    format_statement(FormatStatementParams::new(&formatted, sql, &config))
                        .unwrap()
                        .formatted;
                common::assert_clean_whitespace(&body);
                assert_eq!(config.plpgsql_round_trip_failure(&ast, sql), Ok(None));
                statement
            }
            Err(refusal) => format!("-- left as written: {refusal}\n{sql}"),
        };

        with_settings!({
            omit_expression => true,
            input_file => path,
            snapshot_path => "snapshots/plpgsql",
        }, {
            assert_snapshot!(format!("{name}_{width}"), output);
        });
    }
}

/// `\u{85}` is whitespace to Rust but an identifier character to Postgres, so the type as written
/// gets no space after it that the source doesn't have.
#[test]
fn no_space_after_non_ascii_whitespace_in_a_type() {
    let sql = "do $$ declare x\u{85} int; y x\u{85}%type; begin end $$";
    let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
    let body = PlpgsqlBody::of(&ast, sql).unwrap();
    let formatted = format_plpgsql_body(&ast, &body, &FormatConfig::default()).unwrap();
    assert!(formatted.contains("  y x\u{85}%type;"), "{formatted:?}");
}

/// `RAISE EXCEPTION ''` raises an error with an empty message, and has the same tree as `RAISE`,
/// which raises the current error again.
#[test]
fn a_raise_with_an_empty_message_is_left_as_written() {
    let format = |statement: &str| {
        let sql = format!("do $$ begin {statement} end $$");
        let ast = pgls_query::parse(&sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&ast, &sql).unwrap();
        format_plpgsql_body(&ast, &body, &FormatConfig::default())
    };
    for statement in [
        "raise exception '';",
        "raise '';",
        "raise exception '' using errcode = 'P0001';",
        "perform ''; raise exception '';",
    ] {
        assert_eq!(
            format(statement),
            Err(PlpgsqlRefusal::LostEmptyString),
            "{statement}"
        );
    }
    for statement in ["raise;", "raise exception 'a %', '';", "perform '', E'';"] {
        assert!(format(statement).is_ok(), "{statement}");
    }
}

/// The most bodies that [`unparsable_expressions`] compiles, two for each token of the fixtures'
/// bodies: 2,464 for the fixtures of December 2026, 475 of which compile, about 7 s of CPU in a
/// debug build. More fixtures make the test slower, so the limit is raised knowingly.
const SWEEP_BODIES_MAX: usize = 3_000;

/// Each fixture's body with `check` or `materialized` before one of its tokens, which makes the
/// expression there unparsable, or parse as something else, like `materialized p2`, the column
/// `materialized` with the alias `p2`; before a keyword like `THEN`, the word ends the expression
/// before it. libpg_query checks each expression that PL/pgSQL reads, so most such bodies don't
/// compile, but not what PL/pgSQL builds of them, like the query of the arguments of a cursor.
/// The bodies that compile format without a panic, to a body that compiles to the same function
/// or as written, see [`format_plpgsql_body`]. Each fixture is parsed once, and only the body of
/// its tree changes.
#[test]
fn unparsable_expressions() {
    let dir = Utf8Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/plpgsql");
    let mut fixtures: Vec<_> = dir
        .read_dir_utf8()
        .unwrap()
        .map(|entry| entry.unwrap().into_path())
        .filter(|path| path.extension() == Some("sql"))
        .collect();
    fixtures.sort();
    let config = FormatConfig::default();
    let mut bodies = 0;
    let mut panicked = Vec::new();
    for path in fixtures {
        let sql = std::fs::read_to_string(&path).unwrap();
        let ast = pgls_query::parse(&sql).unwrap().into_root().unwrap();
        let Some(body) = PlpgsqlBody::of(&ast, &sql) else {
            continue;
        };
        for token in &body.split().tokens {
            let at = usize::from(token.range.start());
            let start = usize::from(body.to_statement(token.range).start());
            for word in ["check", "materialized"] {
                bodies += 1;
                assert!(
                    bodies <= SWEEP_BODIES_MAX,
                    "more than {SWEEP_BODIES_MAX} bodies, see `SWEEP_BODIES_MAX`"
                );
                let value = format!("{}{word} {}", &body.value()[..at], &body.value()[at..]);
                let sql = format!("{}{word} {}", &sql[..start], &sql[start..]);
                let mut ast = ast.clone();
                *ast.string_body_mut().unwrap() = value;
                let Some(changed) = PlpgsqlBody::of(&ast, &sql) else {
                    continue;
                };
                if changed.function().is_none() {
                    continue;
                }
                let formatted =
                    std::panic::catch_unwind(|| format_plpgsql_body(&ast, &changed, &config));
                if formatted.is_err() {
                    panicked.push(sql);
                }
            }
        }
    }
    assert!(
        panicked.is_empty(),
        "formatting panicked:\n{}",
        panicked.join("\n\n")
    );
}

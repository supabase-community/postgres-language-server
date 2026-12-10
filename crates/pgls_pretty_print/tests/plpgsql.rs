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

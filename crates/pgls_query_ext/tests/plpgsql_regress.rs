//! Locates the statements, expressions and variables of every PL/pgSQL function and `DO` block of
//! Postgres' regression suite (`pgls_postgres_regress`) that Postgres accepted and libpg_query
//! parses, with `PlpgsqlBody::locate`, and splits them with `PlpgsqlSplit`.
//!
//! An expression found where its text isn't its query fails the test (`PlpgsqlBody::misplaced`).
//! The statements and expressions that aren't found, and the statements and declarations that the
//! splitter doesn't split like the tree has them (`PlpgsqlSplit::tree_differences`) or whose
//! tokens differ from the body lexed without COPY data (`PlpgsqlSplit::lexer_difference`), are
//! snapshotted per version, so that a change shows up in review, and so are the bodies that
//! libpg_query can't parse without a catalog.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

use std::fmt::Write;

use pgls_postgres_regress::{File, Statement, Verdict};
use pgls_query_ext::plpgsql_body::PlpgsqlBody;
use pgls_query_ext::plpgsql_compile::PlpgsqlCompiled;

/// How many characters of a query the report shows.
const REPORTED_CHARS_MAX: usize = 60;

/// What locating the bodies of one version found.
#[derive(Default)]
struct Report {
    bodies: usize,
    statements: usize,
    expressions: usize,
    /// The statements and expressions that weren't found, one line each.
    unlocated: Vec<String>,
    /// The bodies that libpg_query can't parse without a catalog, one line each.
    without_catalog: Vec<String>,
    /// The expressions found where their text isn't their query.
    misplaced: Vec<String>,
}

impl Report {
    /// Locates the body of `statement` of `file`, if it is a PL/pgSQL body.
    fn add(&mut self, file: &File, statement: &Statement) {
        let sql = file.sql(statement);
        let Some(root) = pgls_query::parse(sql)
            .ok()
            .and_then(|parsed| parsed.into_root())
        else {
            return;
        };
        let Some(body) = PlpgsqlBody::of(&root, sql) else {
            return;
        };
        let (line, _) = file.line_col(statement);
        let at = format!("{}:{line}", file.name);
        let function = match body.compiled() {
            PlpgsqlCompiled::Function(function) => function,
            PlpgsqlCompiled::RejectedWithoutCatalog(error) => {
                self.without_catalog.push(format!("{at}: {error}"));
                return;
            }
            PlpgsqlCompiled::Rejected(_) => return,
        };
        let locations = body.locate(function);
        self.bodies += 1;
        for (query, text) in body.misplaced(&locations) {
            self.misplaced
                .push(format!("{at}: {query:?} found at {text:?}"));
        }
        let expressions = locations
            .variables
            .iter()
            .flat_map(|variable| &variable.expressions)
            .map(|expression| (expression, false))
            .chain(locations.statements.iter().flat_map(|stmt| {
                // The arguments of a cursor are found one by one.
                let arguments = stmt.stmt.cursor_arguments();
                stmt.expressions.iter().map(move |expression| {
                    let is_arguments =
                        arguments.is_some_and(|arguments| std::ptr::eq(expression.expr, arguments));
                    (expression, is_arguments && !stmt.arguments.is_empty())
                })
            }));
        for (expression, found) in expressions {
            self.expressions += 1;
            if expression.statement.is_none() && !found {
                let query: String = expression
                    .expr
                    .query
                    .chars()
                    .take(REPORTED_CHARS_MAX)
                    .collect();
                self.unlocated.push(format!("{at}: expression {query:?}"));
            }
        }
        for stmt in &locations.statements {
            // The statements that PL/pgSQL adds have no line.
            if stmt.stmt.lineno() > 0 {
                self.statements += 1;
                if stmt.range.is_none() {
                    self.unlocated.push(format!(
                        "{at}: statement on line {} of the body",
                        stmt.stmt.lineno()
                    ));
                }
            }
        }
    }
}

#[test]
fn plpgsql_bodies_are_located() {
    for version in pgls_postgres_regress::versions() {
        let mut report = Report::default();
        for file in version.files() {
            for statement in &file.statements {
                if statement.verdict == Verdict::Accepted {
                    report.add(&file, statement);
                }
            }
        }
        assert!(
            report.misplaced.is_empty(),
            "PL/pgSQL {} expressions found where their text isn't their query:\n{}",
            version.major,
            report.misplaced.join("\n")
        );
        let mut snapshot = String::new();
        writeln!(
            snapshot,
            "{} bodies, {} statements, {} expressions, {} not located, {} not parsed without a catalog",
            report.bodies,
            report.statements,
            report.expressions,
            report.unlocated.len(),
            report.without_catalog.len()
        )
        .unwrap();
        for line in report.unlocated.iter().chain(&report.without_catalog) {
            writeln!(snapshot, "{line}").unwrap();
        }
        insta::assert_snapshot!(format!("plpgsql_locations_{}", version.major), snapshot);
    }
}

/// What splitting the bodies of one version found.
#[derive(Default)]
struct SplitReport {
    bodies: usize,
    pieces: usize,
    declarations: usize,
    /// The bodies whose statements or declarations the splitter splits differently from the
    /// tree, one line per difference.
    differences: Vec<String>,
}

impl SplitReport {
    /// Splits the body of `statement` of `file`, if it is a PL/pgSQL body that compiles.
    fn add(&mut self, file: &File, statement: &Statement) {
        let sql = file.sql(statement);
        let Some(root) = pgls_query::parse(sql)
            .ok()
            .and_then(|parsed| parsed.into_root())
        else {
            return;
        };
        let Some(body) = PlpgsqlBody::of(&root, sql) else {
            return;
        };
        let Some(function) = body.function() else {
            return;
        };
        let split = body.split();
        self.bodies += 1;
        self.pieces += split.pieces.len();
        self.declarations += split.declarations.len();
        let (line, _) = file.line_col(statement);
        for difference in split.tree_differences(body.value(), function) {
            self.differences
                .push(format!("{}:{line}: {difference}", file.name));
        }
        if let Some(at) = split.lexer_difference(body.value()) {
            self.differences.push(format!(
                "{}:{line}: the tokens differ at {at:?} of the body",
                file.name
            ));
        }
    }
}

#[test]
fn plpgsql_bodies_are_split() {
    for version in pgls_postgres_regress::versions() {
        let mut report = SplitReport::default();
        for file in version.files() {
            for statement in &file.statements {
                if statement.verdict == Verdict::Accepted {
                    report.add(&file, statement);
                }
            }
        }
        let mut snapshot = String::new();
        writeln!(
            snapshot,
            "{} bodies, {} pieces, {} declarations, {} differences",
            report.bodies,
            report.pieces,
            report.declarations,
            report.differences.len()
        )
        .unwrap();
        for line in &report.differences {
            writeln!(snapshot, "{line}").unwrap();
        }
        insta::assert_snapshot!(format!("plpgsql_split_{}", version.major), snapshot);
    }
}

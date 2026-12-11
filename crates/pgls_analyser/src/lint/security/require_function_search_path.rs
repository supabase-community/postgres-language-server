use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::{NodeEnum, protobuf::DefElem};
use pgls_query_ext::function_body::Language;

declare_lint_rule! {
    /// A SQL or PL/pgSQL function or procedure without a safe `search_path` of its own.
    ///
    /// Without `SET search_path`, a function looks up the tables, functions, operators and types
    /// of its body through the `search_path` of the session that calls it. A caller who can
    /// create objects in a schema on that path, or temporary objects, can make the function use
    /// theirs instead. A `SECURITY DEFINER` function runs them with the privileges of its owner.
    ///
    /// The rule reports a function that:
    ///
    /// - doesn't set the `search_path`, or resets it again with a later `RESET`, `RESET ALL` or
    ///   `SET ... TO DEFAULT` clause;
    /// - lists `pg_catalog` after another schema, which can then shadow built-in functions,
    ///   operators and types;
    /// - doesn't list `pg_temp`, so Postgres searches the temporary schema of the session first,
    ///   before every other schema, for tables, views and types
    ///   ([`finalNamespacePath`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/namespace.c#L4236-L4237)).
    ///   This includes `SET search_path = ''`.
    ///
    /// The rule reads the function as the file leaves it: an `ALTER FUNCTION` after it, matched
    /// by name and argument types, sets or resets its `search_path` too, also under the name that
    /// a later `RENAME TO` or `SET SCHEMA` gives it, and a `CREATE OR REPLACE` after it replaces
    /// its options, so only that statement is checked. Statements after a `DROP FUNCTION` of it
    /// or a `DROP SCHEMA ... CASCADE` of its schema are of another function. A statement for a
    /// procedure, like `ALTER PROCEDURE`, doesn't change a function, nor the reverse.
    ///
    /// A `search_path` set `FROM CURRENT` is the one of the session that creates the function,
    /// which the rule doesn't know, so only a missing one is reported there. A SQL function with a
    /// SQL-standard body (`BEGIN ATOMIC` or `RETURN`) is skipped: Postgres resolves its names when
    /// it creates the function. Functions in other languages are skipped.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function app.balance(account int) returns numeric
    /// language sql security definer
    /// as 'select sum(amount) from app.transfers where transfers.account = balance.account';
    /// ```
    ///
    /// ```sql,expect_diagnostic
    /// create function app.balance(account int) returns numeric
    /// language sql security definer set search_path = app, pg_catalog, pg_temp
    /// as 'select sum(amount) from transfers where transfers.account = balance.account';
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function app.balance(account int) returns numeric
    /// language sql security definer set search_path = pg_catalog, app, pg_temp
    /// as 'select sum(amount) from transfers where transfers.account = balance.account';
    /// ```
    ///
    pub RequireFunctionSearchPath {
        version: "next",
        name: "requireFunctionSearchPath",
        severity: Severity::Warning,
        recommended: false,
        sources: &[
            RuleSource::PlpgsqlCheck("no-search-path"),
            RuleSource::PlpgsqlCheck("search-path-catalog-first"),
            RuleSource::PlpgsqlCheck("search-path-pg-temp"),
        ],
    }
}

impl LinterRule for RequireFunctionSearchPath {
    type Options = ();

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let NodeEnum::CreateFunctionStmt(create_fn) = ctx.stmt() else {
            return Vec::new();
        };
        if create_fn.sql_body.is_some()
            || !matches!(
                Language::of(create_fn),
                Some(Language::Sql | Language::PlPgSql)
            )
        {
            return Vec::new();
        }
        // A later `ALTER FUNCTION` changes the options; a later `CREATE OR REPLACE` replaces them.
        let Some(later) = ctx.later_function_actions(create_fn) else {
            return Vec::new();
        };
        let tokens = ctx.tokens();
        let name = tokens.and_then(|tokens| tokens.function_name());
        let kind = if create_fn.is_procedure {
            "Procedure"
        } else {
            "Function"
        };

        let Some((option, setting)) = create_fn.search_path_setting(&later) else {
            let security_definer = later
                .iter()
                .rev()
                .chain([&create_fn.options.as_slice()])
                .find_map(|options| DefElem::find(options, "security"))
                .and_then(DefElem::bool_value)
                .unwrap_or(false);
            let diagnostic = LinterDiagnostic::new(
                rule_category!(),
                name,
                markup! { {kind}" doesn't set the "<Emphasis>"search_path"</Emphasis>"." },
            )
            .detail(
                None,
                "It looks up the objects of its body through the search_path of the session that calls it, where a schema the caller can create objects in, or a temporary object, can shadow them.",
            );
            let diagnostic = if security_definer {
                diagnostic.detail(
                    None,
                    "As SECURITY DEFINER, it runs the objects it finds with the privileges of its owner.",
                )
            } else {
                diagnostic
            };
            return vec![diagnostic.note(markup! {
                "Add "<Emphasis>"SET search_path = pg_catalog, pg_temp"</Emphasis>", with the schemas it uses between them."
            })];
        };
        // `FROM CURRENT` is the search path of the session that creates the function.
        let Some(values) = setting.string_values() else {
            return Vec::new();
        };
        // The locations of a setting of a later `ALTER FUNCTION` are in that statement, so its
        // findings point at the name of the function.
        let tokens = tokens.filter(|_| {
            create_fn.options.iter().any(|own| {
                matches!(&own.node, Some(NodeEnum::DefElem(own)) if std::ptr::eq(own.as_ref(), option))
            })
        });

        let mut diagnostics = Vec::new();
        // Like plpgsql_check, the first occurrence counts, and a name only matches as written.
        if let Some((position, &(_, location))) = values
            .iter()
            .enumerate()
            .find(|(_, (name, _))| *name == "pg_catalog")
            && let Some(first) = values.first().filter(|_| position > 0)
        {
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    tokens.and_then(|tokens| tokens.range_at(location)).or(name),
                    markup! { <Emphasis>"pg_catalog"</Emphasis>" isn't first on the "<Emphasis>"search_path"</Emphasis>" of the "{kind.to_lowercase()}"." },
                )
                .detail(
                    tokens.and_then(|tokens| tokens.range_at(first.1)),
                    "Built-in functions, operators and types can be shadowed by the objects of the schemas before it.",
                )
                .note(markup! { "Move "<Emphasis>"pg_catalog"</Emphasis>" to the front." }),
            );
        }
        if !values.iter().any(|(name, _)| *name == "pg_temp") {
            let span = tokens.and_then(|tokens| {
                let (_, last) = values.last()?;
                Some(
                    tokens
                        .range_at(option.location)?
                        .cover(tokens.range_at(*last)?),
                )
            });
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    span.or(name),
                    markup! { <Emphasis>"pg_temp"</Emphasis>" isn't on the "<Emphasis>"search_path"</Emphasis>" of the "{kind.to_lowercase()}"." },
                )
                .detail(
                    None,
                    "Postgres then searches the temporary schema of the session first, so a temporary table, view or type of the caller shadows the objects of every schema.",
                )
                .note(markup! { "Add "<Emphasis>"pg_temp"</Emphasis>" at the end of the search_path." }),
            );
        }
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("security", "requireFunctionSearchPath", sql)
    }

    #[test]
    fn points_at_the_name_without_a_search_path() {
        assert_eq!(
            spans(
                "create or replace function app.\"F\"(a int) returns int language sql as 'select a'"
            ),
            ["app.\"F\""]
        );
        assert_eq!(
            spans("create procedure p() language plpgsql as $$ begin end $$"),
            ["p"]
        );
    }

    #[test]
    fn points_at_the_search_path() {
        assert_eq!(
            spans(
                "create function f() returns int language sql set search_path = app, 'pg_catalog' as 'select 1'"
            ),
            ["'pg_catalog'", "set search_path = app, 'pg_catalog'"]
        );
        assert_eq!(
            spans(
                "create function f() returns int language sql SET search_path TO '' as 'select 1'"
            ),
            ["SET search_path TO ''"]
        );
    }

    #[test]
    fn points_at_the_name_for_a_search_path_of_a_later_alter() {
        assert_eq!(
            spans(
                "create function app.f() returns int language sql as 'select 1';
                alter function app.f() set search_path = app, pg_catalog"
            ),
            ["app.f", "app.f"]
        );
    }

    /// Later statements follow the function to its new name and schema, and stop at its drop.
    #[test]
    fn follows_renames_and_moves_until_a_drop() {
        assert_eq!(
            spans(
                "create function app.renamed() returns int language sql as 'select 1';
                alter function app.renamed() rename to other_name;
                alter function app.other_name set schema other;
                alter function other.other_name() set search_path = pg_catalog, pg_temp;
                create function app.dropped() returns int language sql as 'select 1';
                drop function app.dropped();
                create or replace function app.dropped() returns int language sql as 'select 1';
                alter function app.dropped() set search_path = pg_catalog, pg_temp;"
            ),
            ["app.dropped"]
        );
    }

    /// A statement for the other kind of routine doesn't find it, and a `DROP SCHEMA ...
    /// CASCADE` of its schema drops it.
    #[test]
    fn stops_at_other_kinds_and_schema_drops() {
        assert_eq!(
            spans(
                "create procedure app.p() language sql as 'select 1';
                alter function app.p() set search_path = pg_catalog, pg_temp;
                create function app.renamed() returns int language sql as 'select 1';
                alter procedure app.renamed() rename to other_name;
                alter function app.renamed() set search_path = pg_catalog, pg_temp;
                create function app.replaced() returns int language sql as 'select 1';
                create or replace procedure app.replaced() language sql set search_path = pg_catalog, pg_temp as 'select 1';
                create function app2.dropped() returns int language sql as 'select 1';
                alter function app2.dropped() rename to still_dropped;
                drop schema app2 cascade;
                create schema app2;
                create function app2.still_dropped() returns int language sql as 'select 1';
                alter function app2.still_dropped() set search_path = pg_catalog, pg_temp;"
            ),
            ["app.p", "app.replaced", "app2.dropped"]
        );
    }
}

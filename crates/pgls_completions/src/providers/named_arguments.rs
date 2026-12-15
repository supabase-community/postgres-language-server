use pgls_catalog::{Function, Snapshot};
use pgls_tokenizer::NamePosition;
use pgls_treesitter::TreesitterContext;

use crate::{
    CompletionItemKind, CompletionText,
    builder::{CompletionBuilder, Description, PossibleCompletionItem},
    providers::ItemText,
    providers::helper::{get_range_to_replace, with_schema_or_alias},
    relevance::{CompletionRelevanceData, filtering::CompletionFilter, scoring::CompletionScore},
};

/// On the name of a named argument, as in `greet(wh| => 'x')`, the names of the parameters of
/// the called function that the call doesn't give yet: not those of its other named arguments,
/// nor the first ones, which its positional arguments fill. With several functions of that
/// name, only the names they all have left: which one the call picks isn't resolved, and a name
/// one of them lacks may not fit.
pub(crate) fn complete_named_arguments<'a>(
    ctx: &TreesitterContext<'a>,
    snapshot: &'a Snapshot,
    builder: &mut CompletionBuilder<'a>,
) {
    let Some(named) = ctx.named_argument() else {
        return;
    };
    let called = &named.function;
    let functions = snapshot.find_functions(&called.name, called.schema.as_deref());
    let Some((first, others)) = functions.split_first() else {
        return;
    };
    let left = |function: &'a Function| {
        function
            .call_arguments()
            .skip(named.positional)
            .filter(|arg| !arg.name.is_empty() && !named.given.contains(&arg.name))
    };

    for arg in left(first) {
        let mut same_type = true;
        let in_all = others.iter().all(|function| {
            left(function)
                .find(|other| other.name == arg.name)
                .inspect(|other| same_type &= other.type_id == arg.type_id)
                .is_some()
        });
        if !in_all {
            continue;
        }

        let relevance = CompletionRelevanceData::NamedArgument(arg);
        builder.add_item(PossibleCompletionItem {
            label: arg.name.clone().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new(first.name.clone()),
            kind: CompletionItemKind::Parameter,
            completion_text: ItemText::Ready(CompletionText {
                is_snippet: false,
                range: get_range_to_replace(ctx),
                // `param_name` in `func_arg_expr`:
                // https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L16715
                text: with_schema_or_alias(ctx, &arg.name, None, NamePosition::TypeFunctionName),
            }),
            detail: same_type
                .then(|| snapshot.find_type_by_id(arg.type_id))
                .flatten()
                .map(|t| t.format.as_str().into()),
        });
    }
}

#[cfg(test)]
mod tests {
    use pgls_test_utils::QueryWithCursorPosition;
    use sqlx::{Executor, PgPool};

    use crate::{
        complete,
        test_helper::{get_test_deps, get_test_params},
    };

    /// Every item offered at the cursor of `sql`, as `kind label: detail => text`.
    async fn items_at(pool: &PgPool, sql: &str) -> Vec<String> {
        let (tree, snapshot) = get_test_deps(None, sql.into(), pool).await;
        complete(get_test_params(&tree, &snapshot, sql.into()))
            .into_iter()
            .map(|item| {
                format!(
                    "{} {}: {} => {}",
                    item.kind,
                    item.label,
                    item.detail.unwrap_or_default(),
                    item.completion_text.map(|t| t.text).unwrap_or_default()
                )
            })
            .collect()
    }

    #[pgls_test_utils::db_test]
    async fn completes_the_parameters_of_the_called_function(pool: PgPool) {
        pool.execute(
            r#"
            create table users (id int, name text);
            create function greet(who text, loud bool default false, "Times" int default 1)
              returns text language sql as 'select who';
            create procedure log_greeting(who text, out said text)
              language sql as 'select who';
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            format!("select greet(wh{cursor} => 'x') from users"),
            format!("select greet(wh{cursor}=> 'x') from users"),
            format!("select greet(wh{cursor} := 'x') from users"),
            format!("select public.greet(wh{cursor} => 'x')"),
            format!("select upper(greet(wh{cursor} => 'x'))"),
        ] {
            assert_eq!(
                items_at(&pool, &sql).await,
                ["Parameter who: text => who"],
                "{sql}"
            );
        }

        // After another argument, `lo :=` is an error in the tree.
        assert_eq!(
            items_at(
                &pool,
                &format!("select greet('x', lo{cursor} := true) from users")
            )
            .await,
            ["Parameter loud: boolean => loud"]
        );

        // Every name, quoted where it has to be.
        assert_eq!(
            items_at(&pool, &format!("select greet({cursor} => true)")).await,
            [
                r#"Parameter Times: integer => "Times""#,
                "Parameter loud: boolean => loud",
                "Parameter who: text => who",
            ]
        );

        // `CALL` passes the output arguments of a procedure too.
        assert_eq!(
            items_at(
                &pool,
                &format!("call log_greeting('x', sa{cursor} => null)")
            )
            .await,
            ["Parameter said: text => said"]
        );
    }

    /// Not the parameters that the call already gives: those of the other named arguments, and
    /// the first ones, which the positional arguments before them fill, as Postgres assigns them
    /// (`MatchNamedCall`), so that a name given twice isn't offered.
    #[pgls_test_utils::db_test]
    async fn leaves_out_the_parameters_already_given(pool: PgPool) {
        pool.execute(
            r#"
            create function greet(who text, loud bool default false, "Times" int default 1)
              returns text language sql as 'select who';
            create function greet(who varchar, loud bool, quiet bool) returns text
              language sql as 'select who';
            create function wave(who text, loud bool default false, "Times" int default 1)
              returns text language sql as 'select who';
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            format!("select wave(who => 'x', {cursor} => true)"),
            format!("select wave(who := 'x', {cursor} := true)"),
            format!("select wave({cursor} => true, who => 'x')"),
            format!("select wave('x', {cursor} => true)"),
            format!("select wave('x', {cursor} := true)"),
        ] {
            assert_eq!(
                items_at(&pool, &sql).await,
                [
                    r#"Parameter Times: integer => "Times""#,
                    "Parameter loud: boolean => loud",
                ],
                "{sql}"
            );
        }

        for sql in [
            format!("select wave('x', {cursor} => 1, loud => true)"),
            format!("select wave('x', true, {cursor} => 1)"),
            format!("select wave(loud => true, who => 'x', {cursor} => 1)"),
        ] {
            assert_eq!(
                items_at(&pool, &sql).await,
                [r#"Parameter Times: integer => "Times""#],
                "{sql}"
            );
        }

        // A quoted name.
        assert_eq!(
            items_at(
                &pool,
                &format!(r#"select wave("Times" => 1, {cursor} => true)"#)
            )
            .await,
            [
                "Parameter loud: boolean => loud",
                "Parameter who: text => who",
            ]
        );

        // Of the overloads of `greet`, `loud` is the only name left in both.
        assert_eq!(
            items_at(&pool, &format!("select greet('x', {cursor} => true)")).await,
            ["Parameter loud: boolean => loud"]
        );
    }

    /// Of several functions of the name, only the names they all have, and the type only where
    /// it's the same.
    #[pgls_test_utils::db_test]
    async fn completes_the_names_common_to_the_overloads(pool: PgPool) {
        pool.execute(
            r#"
            create function greet(who text, loud bool) returns text
              language sql as 'select who';
            create function greet(who varchar, times int) returns text
              language sql as 'select who';
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        assert_eq!(
            items_at(&pool, &format!("select greet({cursor} => 'x')")).await,
            ["Parameter who:  => who"]
        );
    }

    /// Unless the cursor is on the name of a named argument of a known function, no names.
    #[pgls_test_utils::db_test]
    async fn no_names_where_unsure(pool: PgPool) {
        pool.execute(
            r#"
            create function greet(who text) returns text language sql as 'select who';
            create schema other;
            create function other.greet(whom text) returns text language sql as 'select whom';
            "#,
        )
        .await
        .unwrap();
        let cursor = QueryWithCursorPosition::cursor_marker();

        // `greet` in either schema: no name is common.
        for sql in [
            format!("select greet(wh{cursor} => 'x')"),
            format!("select nope(wh{cursor} => 'x')"),
            format!("select greet((wh{cursor} => 'x'))"),
        ] {
            assert_eq!(items_at(&pool, &sql).await, Vec::<String>::new(), "{sql}");
        }
        assert_eq!(
            items_at(&pool, &format!("select other.greet(wh{cursor} => 'x')")).await,
            ["Parameter whom: text => whom"]
        );
        assert!(
            !items_at(&pool, &format!("select greet(wh{cursor})"))
                .await
                .iter()
                .any(|item| item.starts_with("Parameter")),
        );
    }
}

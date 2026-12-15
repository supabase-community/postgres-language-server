use pgls_resolve::FunctionContext;
use pgls_tokenizer::NamePosition;
use pgls_treesitter::TreesitterContext;

use crate::{
    CompletionItemKind, CompletionText,
    builder::{CompletionBuilder, Description, PossibleCompletionItem},
    providers::ItemText,
    providers::helper::get_range_to_replace,
    relevance::{CompletionRelevanceData, filtering::CompletionFilter, scoring::CompletionScore},
};

use super::helper::with_schema_or_alias;

/// The names of the function whose body is completed: the named parameters, and in a PL/pgSQL
/// function the variables and the names of `ALIAS FOR` declarations in scope at the cursor, see
/// [`PlpgsqlScope::visible_variables`] and [`PlpgsqlScope::visible_aliases`], or after `label.`
/// the variables of the blocks with the label, see [`PlpgsqlScope::labelled_variables`]. A
/// variable or alias hides a parameter of the same name. Positional references like `$1` have no
/// name to complete.
///
/// [`PlpgsqlScope::visible_variables`]: pgls_resolve::PlpgsqlScope::visible_variables
/// [`PlpgsqlScope::visible_aliases`]: pgls_resolve::PlpgsqlScope::visible_aliases
/// [`PlpgsqlScope::labelled_variables`]: pgls_resolve::PlpgsqlScope::labelled_variables
pub(crate) fn complete_parameters<'a>(
    ctx: &TreesitterContext<'a>,
    function: Option<&'a FunctionContext>,
    builder: &mut CompletionBuilder<'a>,
) {
    let Some(function) = function else {
        return;
    };

    let label = ctx.tail_qualifier_sanitized();
    let variables = function
        .plpgsql
        .as_ref()
        .map(|scope| match &label {
            Some(label) => scope.labelled_variables(label),
            None => scope.visible_variables(),
        })
        .unwrap_or_default();

    for &variable in &variables {
        let relevance = CompletionRelevanceData::Variable(&variable.name);

        builder.add_item(PossibleCompletionItem {
            label: variable.name.clone().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new(function.function_name.clone()),
            kind: CompletionItemKind::Variable,
            completion_text: ItemText::Ready(CompletionText {
                is_snippet: false,
                range: get_range_to_replace(ctx),
                text: with_schema_or_alias(ctx, &variable.name, None, NamePosition::ColId),
            }),
            detail: variable.type_name.as_deref().map(Into::into),
        });
    }

    let aliases = match (&function.plpgsql, &label) {
        (Some(scope), None) => scope.visible_aliases(),
        _ => Vec::new(),
    };
    for alias in &aliases {
        let relevance = CompletionRelevanceData::Variable(&alias.name);
        // The type of the variable or parameter that the alias names.
        let detail = function.plpgsql_datum_named(&alias.name).and_then(|dno| {
            match function.params.get(dno) {
                Some(param) => Some(param.type_label()),
                None => function
                    .plpgsql
                    .as_ref()?
                    .names
                    .variables
                    .iter()
                    .find(|variable| variable.dno == dno)?
                    .type_name
                    .clone(),
            }
        });

        builder.add_item(PossibleCompletionItem {
            label: alias.name.clone().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new(function.function_name.clone()),
            kind: CompletionItemKind::Variable,
            completion_text: ItemText::Ready(CompletionText {
                is_snippet: false,
                range: get_range_to_replace(ctx),
                text: with_schema_or_alias(ctx, &alias.name, None, NamePosition::ColId),
            }),
            detail: detail.map(Into::into),
        });
    }

    for param in &function.params {
        let Some(name) = param.name.as_deref() else {
            continue;
        };
        if variables.iter().any(|variable| variable.name == name)
            || aliases.iter().any(|alias| alias.name == name)
        {
            continue;
        }
        let relevance = CompletionRelevanceData::Parameter { function, param };

        builder.add_item(PossibleCompletionItem {
            label: name.to_owned().into(),
            score: CompletionScore::from(relevance.clone()),
            filter: CompletionFilter::from(relevance),
            description: Description::new(function.function_name.clone()),
            kind: CompletionItemKind::Parameter,
            completion_text: ItemText::Ready(CompletionText {
                is_snippet: false,
                range: get_range_to_replace(ctx),
                text: with_schema_or_alias(ctx, name, None, NamePosition::ColId),
            }),
            detail: Some(param.type_label().into()),
        });
    }
}

#[cfg(test)]
mod tests {
    use pgls_resolve::{FunctionContext, FunctionParam};
    use pgls_test_utils::QueryWithCursorPosition;
    use sqlx::{Executor, PgPool};

    use crate::{
        CompletionItemKind, complete,
        test_helper::{get_test_deps, get_test_params},
    };

    /// The body of `fn(user_id int4, names text[], int4)` in a database with a table `users`.
    struct Body<'a> {
        pool: &'a PgPool,
        function: FunctionContext,
    }

    impl<'a> Body<'a> {
        async fn new(pool: &'a PgPool) -> Self {
            pool.execute("create table users (id int4 primary key, name text);")
                .await
                .expect("setup");
            let param = |name: Option<&str>, type_name: &str, is_array| FunctionParam {
                name: name.map(str::to_owned),
                type_schema: Some("pg_catalog".to_owned()),
                type_name: type_name.to_owned(),
                is_array,
                mode: pgls_query::protobuf::FunctionParameterMode::FuncParamIn,
            };
            let function = FunctionContext {
                function_name: "fn".to_owned(),
                params: vec![
                    param(Some("user_id"), "int4", false),
                    param(Some("names"), "text", true),
                    param(None, "int4", false),
                ],
                plpgsql: None,
                volatility: None,
            };
            Self { pool, function }
        }

        /// The body of a PL/pgSQL function `fn(user_id int4)` with the names in scope at its
        /// `expression`th expression.
        fn plpgsql(&self, expression: usize) -> Self {
            self.plpgsql_of(
                "create function fn(user_id int4) returns void language plpgsql as $$
                declare
                  user_name text;
                begin
                  declare user_id int8; begin perform 1; end;
                  perform 2;
                end $$",
                expression,
            )
        }

        /// The PL/pgSQL function that `sql` creates, with the names in scope at its
        /// `expression`th expression.
        fn plpgsql_of(&self, sql: &str, expression: usize) -> Self {
            let stmt = pgls_query::parse(sql)
                .expect("valid sql")
                .into_root()
                .expect("one statement");
            let body =
                pgls_query_ext::plpgsql_body::PlpgsqlBody::of(&stmt, sql).expect("a PL/pgSQL body");
            let (_, function) = FunctionContext::plpgsql(&stmt, &body, &[])
                .expect("a PL/pgSQL function")
                .into_iter()
                .nth(expression)
                .expect("the expression");
            Self {
                pool: self.pool,
                function,
            }
        }

        /// The parameters and variables offered at the cursor of `sql`, as
        /// `label: detail => text`.
        async fn parameters_at(&self, sql: &str) -> Vec<String> {
            let (tree, snapshot) = get_test_deps(None, sql.into(), self.pool).await;
            let mut params = get_test_params(&tree, &snapshot, sql.into());
            params.function = Some(&self.function);
            complete(params)
                .into_iter()
                .filter(|item| {
                    matches!(
                        item.kind,
                        CompletionItemKind::Parameter | CompletionItemKind::Variable
                    )
                })
                .map(|item| {
                    format!(
                        "{}: {} => {}",
                        item.label,
                        item.detail.unwrap_or_default(),
                        item.completion_text.map(|t| t.text).unwrap_or_default()
                    )
                })
                .collect()
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_parameters_where_a_value_is_expected(pool: PgPool) {
        let body = Body::new(&pool).await;
        let cursor = QueryWithCursorPosition::cursor_marker();

        assert_eq!(
            body.parameters_at(&format!("select * from users where id = u{cursor}"))
                .await,
            ["user_id: int4 => user_id"]
        );
        assert_eq!(
            body.parameters_at(&format!("select na{cursor} from users"))
                .await,
            ["names: text[] => names"]
        );
        assert_eq!(
            body.parameters_at(&format!("select fn.{cursor}")).await,
            ["names: text[] => names", "user_id: int4 => user_id"]
        );
        assert_eq!(
            body.parameters_at(&format!(
                "update users set name = names[1] where id = {cursor}"
            ))
            .await,
            ["names: text[] => names", "user_id: int4 => user_id"]
        );
    }

    /// A call's arguments are values, in calls nested in calls and after the `=>` of a named
    /// argument.
    #[pgls_test_utils::db_test]
    async fn completes_parameters_in_call_arguments(pool: PgPool) {
        let body = Body::new(&pool).await;
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            format!("select length(u{cursor}) from users"),
            format!("select upper(lower(u{cursor})) from users"),
            format!("select * from users where id = abs(u{cursor})"),
            format!("select make_interval(days => u{cursor})"),
        ] {
            assert_eq!(
                body.parameters_at(&sql).await,
                ["user_id: int4 => user_id"],
                "{sql}"
            );
        }

        assert_eq!(
            body.plpgsql(1)
                .parameters_at(&format!("select length(user_n{cursor})"))
                .await,
            ["user_name: text => user_name"]
        );

        // The name of the function isn't a value.
        assert_eq!(
            body.parameters_at(&format!("select u{cursor}(name) from users"))
                .await,
            Vec::<String>::new(),
        );
    }

    /// Right before a cast, in a call or not.
    #[pgls_test_utils::db_test]
    async fn completes_parameters_before_a_cast(pool: PgPool) {
        let body = Body::new(&pool).await;
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            format!("select u{cursor}::text from users"),
            format!("select lower(u{cursor}::text) from users"),
        ] {
            assert_eq!(
                body.parameters_at(&sql).await,
                ["user_id: int4 => user_id"],
                "{sql}"
            );
        }
        assert_eq!(
            body.plpgsql(1)
                .parameters_at(&format!("select lower(user_n{cursor}::text)"))
                .await,
            ["user_name: text => user_name"]
        );
    }

    /// The name of a named argument is a parameter of the called function, not of the one whose
    /// body is completed.
    #[pgls_test_utils::db_test]
    async fn completes_named_arguments_in_a_body(pool: PgPool) {
        let body = Body::new(&pool).await;
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            format!("select make_interval(da{cursor} => 1)"),
            format!("select make_interval(da{cursor} := user_id)"),
        ] {
            assert_eq!(
                body.plpgsql(1).parameters_at(&sql).await,
                ["days: integer => days"],
                "{sql}"
            );
        }
    }

    #[pgls_test_utils::db_test]
    async fn no_parameters_where_a_name_is_expected(pool: PgPool) {
        let body = Body::new(&pool).await;
        let cursor = QueryWithCursorPosition::cursor_marker();

        for sql in [
            format!("select * from u{cursor}"),
            format!("select users.{cursor} from users"),
            format!("update users set {cursor}"),
            format!("insert into users ({cursor}"),
            format!("select 1::u{cursor}"),
        ] {
            assert_eq!(
                body.parameters_at(&sql).await,
                Vec::<String>::new(),
                "{sql}"
            );
        }
    }

    /// After the label of a block, its variables, also one that an inner block shadows, and
    /// after the name of the function, its parameters and the variables PL/pgSQL declares.
    #[pgls_test_utils::db_test]
    async fn completes_the_variables_of_a_label(pool: PgPool) {
        let cursor = QueryWithCursorPosition::cursor_marker();
        let body = Body::new(&pool).await.plpgsql_of(
            "create function fn(user_id int4) returns void language plpgsql as $$
            <<top>>
            declare
              total int8;
              user_name text;
            begin
              <<inner>>
              declare
                total text;
                later int4 := 1;
              begin
                perform 1;
              end;
            end $$",
            1,
        );

        assert_eq!(
            body.parameters_at(&format!("select top.{cursor}")).await,
            ["total: int8 => total", "user_name: text => user_name"]
        );
        assert_eq!(
            body.parameters_at(&format!("select inner.{cursor}")).await,
            ["later: int4 => later", "total: text => total"]
        );
        assert_eq!(
            body.parameters_at(&format!("select fn.{cursor}")).await,
            ["found: bool => found", "user_id: int4 => user_id"]
        );
        // Not after a name that is no label, nor after two names.
        for sql in [
            format!("select other.{cursor}"),
            format!("select top.total.{cursor}"),
        ] {
            assert_eq!(
                body.parameters_at(&sql).await,
                Vec::<String>::new(),
                "{sql}"
            );
        }
    }

    #[pgls_test_utils::db_test]
    async fn completes_the_variables_in_scope(pool: PgPool) {
        let cursor = QueryWithCursorPosition::cursor_marker();
        let sql = format!("select * from users where id = {cursor}");
        let body = Body::new(&pool).await;

        // In the inner block, its `user_id` hides the parameter.
        assert_eq!(
            body.plpgsql(0).parameters_at(&sql).await,
            [
                "found: bool => found",
                "user_id: int8 => user_id",
                "user_name: text => user_name"
            ]
        );
        // After it, the parameter is in scope again.
        assert_eq!(
            body.plpgsql(1).parameters_at(&sql).await,
            [
                "found: bool => found",
                "user_id: int4 => user_id",
                "user_name: text => user_name"
            ]
        );
    }
}

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

//! The semantic tokens of PL/pgSQL functions, without a database: those of the statements and
//! expressions of the body, and of the names it declares, like the workspace puts them together.

use std::sync::Arc;

use pgls_catalog::{Catalog, Snapshot};
use pgls_resolve::FunctionContext;
use pgls_semantic_tokens::{
    SemanticToken, SemanticTokenKind, SemanticTokensParams, semantic_tokens,
    semantic_tokens_of_declarations,
};

/// A `CREATE FUNCTION` of a PL/pgSQL function.
struct Function<'a> {
    sql: &'a str,
}

impl Function<'_> {
    /// The tokens of the function, in its text.
    fn tokens(&self) -> Vec<SemanticToken> {
        let root = pgls_query::parse(self.sql).unwrap().into_root().unwrap();
        let parsed = pgls_query::parse_plpgsql(self.sql).unwrap();
        let function = parsed.function().unwrap();
        let catalog = Catalog::from_snapshot(Arc::new(Snapshot::default()));
        let embedded = FunctionContext::plpgsql_statements(&root, self.sql, function);
        let mut tokens: Vec<SemanticToken> = embedded
            .iter()
            .find_map(|(_, function)| function.as_ref()?.plpgsql.as_ref())
            .map(|scope| semantic_tokens_of_declarations(&scope.names))
            .unwrap_or_default();
        for (stmt, function) in &embedded {
            let Some(root) = pgls_query::parse(&stmt.sql)
                .ok()
                .and_then(|p| p.into_root())
            else {
                continue;
            };
            tokens.extend(
                semantic_tokens(SemanticTokensParams {
                    stmt: &root,
                    sql: &stmt.sql,
                    catalog: &catalog,
                    search_path: &[],
                    function: function.as_ref(),
                })
                .into_iter()
                .map(|token| SemanticToken {
                    range: stmt.offsets.range_to_source(token.range) + stmt.range.start(),
                    ..token
                }),
            );
        }
        tokens.sort_by_key(|token| token.range.start());
        tokens
    }

    /// The function with each token marked as `[text:kind]`.
    fn highlighted(&self) -> String {
        let mut result = self.sql.to_owned();
        for token in self.tokens().iter().rev() {
            let kind = match token.kind {
                SemanticTokenKind::Namespace => "namespace",
                SemanticTokenKind::Class => "class",
                SemanticTokenKind::Property => "property",
                SemanticTokenKind::Function => "function",
                SemanticTokenKind::Type => "type",
                SemanticTokenKind::Parameter => "parameter",
                SemanticTokenKind::EnumMember => "enumMember",
                SemanticTokenKind::Variable => "variable",
            };
            result.insert_str(usize::from(token.range.end()), &format!(":{kind}]"));
            result.insert(usize::from(token.range.start()), '[');
        }
        result
    }
}

#[test]
fn variables_parameters_and_their_declarations() {
    let function = Function {
        sql: "create function totals(customer int) returns int language plpgsql as $$
declare
  total int := 0;
  r record;
  c1 cursor (p int) for select p;
begin
  for i in 1..customer loop
    total := total + i;
  end loop;
  <<totals_block>>
  declare
    total numeric := $1;
  begin
    perform total, totals_block.total;
  end;
  for item in c1(1) loop
    perform item;
  end loop;
  if found then
    return total;
  end if;
end $$",
    };
    insta::assert_snapshot!(function.highlighted());
}

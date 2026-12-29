#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails on unexpected data; clippy exempts `#[test]` functions, not their helpers"
)]

//! The semantic tokens of PL/pgSQL functions, without a database: those of the statements and
//! expressions of the body, of the names it declares, and of the names its statements name without
//! an expression for them, like the workspace puts them together.

use std::sync::Arc;

use pgls_catalog::{Catalog, Snapshot};
use pgls_resolve::FunctionContext;
use pgls_semantic_tokens::{
    SemanticToken, SemanticTokenKind, SemanticTokensParams, semantic_tokens,
    semantic_tokens_of_declarations, semantic_tokens_of_targets,
};

/// A `CREATE FUNCTION` of a PL/pgSQL function.
struct Function<'a> {
    sql: &'a str,
}

impl Function<'_> {
    /// The tokens of the function, in its text.
    fn tokens(&self) -> Vec<SemanticToken> {
        let root = pgls_query::parse(self.sql).unwrap().into_root().unwrap();
        let body = pgls_query_ext::plpgsql_body::PlpgsqlBody::of(&root, self.sql).unwrap();
        let catalog = Catalog::from_snapshot(Arc::new(Snapshot::default()));
        let embedded = FunctionContext::plpgsql_statements(&root, &body);
        let mut tokens: Vec<SemanticToken> = embedded
            .iter()
            .find_map(|(_, function)| function.as_ref()?.plpgsql.as_ref())
            .map(|scope| {
                let mut tokens = semantic_tokens_of_declarations(&scope.names);
                tokens.extend(semantic_tokens_of_targets(&scope.names, self.sql));
                tokens
            })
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
        assert_no_overlap(&tokens);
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

/// Tokens that overlap are invalid in the LSP: each starts after the one before it ends.
fn assert_no_overlap(tokens: &[SemanticToken]) {
    for pair in tokens.windows(2) {
        assert!(
            pair[0].range.end() <= pair[1].range.start(),
            "overlapping tokens: {pair:?}"
        );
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

#[test]
fn targets_of_statements() {
    let function = Function {
        sql: r#"create function targets(n int) returns int language plpgsql as $$
<<"Blk">>
declare
  total int := 0;
  r record;
  t alias for total;
  c cursor for select 1;
  counted int;
begin
  total := n;
  "Blk".total = total + 1;
  t := 2;
  targets.n := n + 1;
  select 1 into total;
  execute 'select 1' into strict total;
  for r in select 1 as f loop
    r.f := 1;
  end loop;
  open c;
  fetch c into total;
  get diagnostics counted = row_count;
  return total;
end $$"#,
    };
    insta::assert_snapshot!(function.highlighted());
}

#[test]
fn cursors_and_aliases() {
    let function = Function {
        sql: r#"create function cursors(n int, rc refcursor) returns int language plpgsql as $$
<<blk>>
declare
  c cursor (p int) for select p;
  total int := 0;
  a alias for $1;
  t alias for blk.total;
  u alias for t;
begin
  open c(1);
  fetch c into total;
  fetch next from blk.c into total;
  move relative 2 in c;
  close c;
  for item in c(a) loop
    u := a + item.p;
  end loop;
  open rc for select 1;
  close rc;
  return t;
end $$"#,
    };
    insta::assert_snapshot!(function.highlighted());
}

#[test]
fn record_fields() {
    let function = Function {
        sql: r#"create function fields(p int) returns int language plpgsql as $$
<<blk>>
declare
  r record;
  c cursor for select 1 as f;
begin
  select 1 as f into r;
  r.f := r.f + p;
  blk.r.f := blk.r."f";
  for item in c loop
    r."f" := item.f;
  end loop;
  return r.f;
end $$"#,
    };
    insta::assert_snapshot!(function.highlighted());
}

#[test]
fn function_labels_cursor_arguments_and_type_copies() {
    let function = Function {
        sql: r#"create function named(n int) returns int language plpgsql as $$
<<blk>>
declare
  total int := 0;
  c cursor (p int, q int) for select c.p + q;
  copy blk.total%type;
  r record;
  a alias for r.f;
begin
  named.n := named.n + 1;
  open c(q := 1, p => 2);
  for item in c(p := 1, q := 2) loop
    total := total + item.p;
  end loop;
  return a.f + copy;
end $$"#,
    };
    insta::assert_snapshot!(function.highlighted());
}

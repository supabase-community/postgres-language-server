mod derived_relations;
mod insert_columns;
mod object_references;
mod parameters;
mod relations;
mod returning_aliases;
mod select_columns;
mod table_aliases;
mod where_columns;

use std::slice::Iter;

/// The named nodes of `kinds` at and below `root`, in file order, a node before the ones in it.
///
/// It finds what the query `[(kind_1) (kind_2)] @node` does, which would take 13 ms to compile:
/// tree-sitter reads the whole parse table of the grammar for every query.
///
/// Cost: O(nodes of the tree), like running a query. A loop, since trees can be deep.
fn nodes_of_kinds<'a>(root: tree_sitter::Node<'a>, kinds: &[&str]) -> Vec<tree_sitter::Node<'a>> {
    let language = root.language();
    let ids: Vec<u16> = kinds
        .iter()
        .map(|kind| language.id_for_node_kind(kind, true))
        .collect();
    let mut nodes = vec![];
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if ids.contains(&node.kind_id()) {
            nodes.push(node);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return nodes;
            }
        }
    }
}

/// Compiles one query each, for [`compile_queries`] and [`compile_query`].
const COMPILERS: [fn() -> bool; 6] = [
    derived_relations::compile,
    insert_columns::compile,
    object_references::compile,
    select_columns::compile,
    table_aliases::compile,
    where_columns::compile,
];

/// Compiles all the queries, which otherwise compile on their first use: the first completion
/// would pay for it, about 85 ms in all. The LSP calls it on a blocking thread at startup. A
/// use of a query while it compiles waits for it, as on a first use. Returns whether all of them
/// compiled: a query that doesn't finds nothing.
pub fn compile_queries() -> bool {
    // Not short-circuiting: each is compiled.
    COMPILERS
        .map(|compiler| compiler())
        .iter()
        .all(|compiled| *compiled)
}

/// Compiles the query at `index`, for a host with a single thread that does other work in between,
/// like the browser. Returns whether there is one, so a caller counts up until it returns `false`.
pub fn compile_query(index: usize) -> bool {
    let Some(compiler) = COMPILERS.get(index) else {
        return false;
    };
    compiler();
    true
}

pub use derived_relations::*;
pub use insert_columns::*;
pub use object_references::*;
pub use parameters::*;
pub use relations::*;
pub use returning_aliases::*;
pub use select_columns::*;
pub use table_aliases::*;
pub use where_columns::*;

#[derive(Debug)]
pub enum QueryResult<'a> {
    DerivedRelation(DerivedRelationMatch<'a>),
    Relation(RelationMatch<'a>),
    Parameter(ParameterMatch<'a>),
    TableAliases(TableAliasMatch<'a>),
    ReturningAliases(ReturningAliasMatch<'a>),
    SelectClauseColumns(SelectColumnMatch<'a>),
    InsertClauseColumns(InsertColumnMatch<'a>),
    WhereClauseColumns(WhereColumnMatch<'a>),
}

impl QueryResult<'_> {
    pub fn within_range(&self, range: &tree_sitter::Range) -> bool {
        match self {
            QueryResult::DerivedRelation(m) => {
                let node_range = m.item.range();

                node_range.start_point >= range.start_point
                    && node_range.end_point <= range.end_point
            }
            QueryResult::Relation(rm) => {
                let start = match rm.schema {
                    Some(s) => s.start_position(),
                    None => rm.table.start_position(),
                };

                let end = rm.table.end_position();

                start >= range.start_point && end <= range.end_point
            }
            Self::Parameter(pm) => {
                let node_range = pm.node.range();

                node_range.start_point >= range.start_point
                    && node_range.end_point <= range.end_point
            }
            QueryResult::TableAliases(m) => {
                let start = m.table.start_position();
                let end = m.alias.end_position();
                start >= range.start_point && end <= range.end_point
            }
            QueryResult::ReturningAliases(m) => {
                let start = m.table.start_position();
                let end = m.returning.end_position();
                start >= range.start_point && end <= range.end_point
            }
            Self::SelectClauseColumns(cm) => {
                let start = match cm.alias {
                    Some(n) => n.start_position(),
                    None => cm.column.start_position(),
                };

                let end = cm.column.end_position();

                start >= range.start_point && end <= range.end_point
            }
            Self::WhereClauseColumns(cm) => {
                let start = match cm.alias {
                    Some(n) => n.start_position(),
                    None => cm.column.start_position(),
                };

                let end = cm.column.end_position();

                start >= range.start_point && end <= range.end_point
            }
            Self::InsertClauseColumns(cm) => {
                let start = cm.column.start_position();
                let end = cm.column.end_position();
                start >= range.start_point && end <= range.end_point
            }
        }
    }
}

// This trait enforces that for any `Self` that implements `Query`,
// its &Self must implement TryFrom<&QueryResult>
pub(crate) trait QueryTryFrom<'a>: Sized {
    type Ref: TryFrom<&'a QueryResult<'a>, Error = String>;
}

pub(crate) trait Query<'a>: QueryTryFrom<'a> {
    fn execute(root_node: tree_sitter::Node<'a>, stmt: &'a str) -> Vec<QueryResult<'a>>;
}

pub struct TreeSitterQueriesExecutor<'a> {
    root_node: tree_sitter::Node<'a>,
    stmt: &'a str,
    results: Vec<QueryResult<'a>>,
}

impl<'a> TreeSitterQueriesExecutor<'a> {
    pub fn new(root_node: tree_sitter::Node<'a>, stmt: &'a str) -> Self {
        Self {
            root_node,
            stmt,
            results: vec![],
        }
    }

    #[allow(
        private_bounds,
        reason = "callers pick one of the queries of this module; they don't implement `Query`"
    )]
    pub fn add_query_results<Q: Query<'a>>(&mut self) {
        let mut results = Q::execute(self.root_node, self.stmt);
        self.results.append(&mut results);
    }

    pub fn get_iter(&self, range: Option<&'a tree_sitter::Range>) -> QueryResultIter<'_> {
        match range {
            Some(r) => QueryResultIter::new(&self.results).within_range(r),
            None => QueryResultIter::new(&self.results),
        }
    }
}

pub struct QueryResultIter<'a> {
    inner: Iter<'a, QueryResult<'a>>,
    range: Option<&'a tree_sitter::Range>,
}

impl<'a> QueryResultIter<'a> {
    pub(crate) fn new(results: &'a Vec<QueryResult<'a>>) -> Self {
        Self {
            inner: results.iter(),
            range: None,
        }
    }

    fn within_range(mut self, r: &'a tree_sitter::Range) -> Self {
        self.range = Some(r);
        self
    }
}

impl<'a> Iterator for QueryResultIter<'a> {
    type Item = &'a QueryResult<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        // Not recursion: a statement can have any number of results outside the range.
        let range = self.range;
        self.inner
            .find(|next| range.is_none_or(|range| next.within_range(range)))
    }
}

#[cfg(test)]
mod tests {
    use tree_sitter::StreamingIterator;

    use crate::queries::{
        ParameterMatch, RelationMatch, TableAliasMatch, TreeSitterQueriesExecutor,
    };

    /// The query whose `@target`s `returning_aliases::targets` finds. It takes 42 ms to compile.
    const RETURNING_QUERY: &str = r#"
    [
        (statement (insert (table_reference) @target) (returning) @returning)
        (statement (update (update_target (table_reference) @target)) (returning) @returning)
        (delete_statement (from (table_reference) @target) (returning) @returning)
        (statement (merge (keyword_into) . (table_reference) @target) (returning) @returning)
    ]
"#;

    /// The walks find the same nodes, in the same order, as the queries they replace, in Postgres'
    /// regression SQL: in every statement, and in those with RETURNING also while they are typed,
    /// with a word missing, and in a file with the next statement.
    #[test]
    fn walks_find_what_queries_find() {
        let language = pgls_treesitter_grammar::LANGUAGE.into();
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).unwrap();
        let query = |text: &str| tree_sitter::Query::new(&language, text).unwrap();
        let kinds: [(&[&str], _); 3] = [
            (&["table_reference"], query("(table_reference) @node")),
            (&["where"], query("(where) @node")),
            (
                &["object_reference", "parameter"],
                query("[(object_reference) (parameter)] @node"),
            ),
        ];
        let returning = query(RETURNING_QUERY);

        let mut texts = 0;
        let mut found = [0; 4];
        let mut check = |sql: &str| {
            let tree = parser.parse(sql, None).unwrap();
            let root = tree.root_node();
            let matches = |query: &tree_sitter::Query| {
                let mut cursor = tree_sitter::QueryCursor::new();
                let mut matches = cursor.matches(query, root, sql.as_bytes());
                let mut nodes = vec![];
                while let Some(m) = matches.next() {
                    nodes.push(m.captures().iter().map(|c| c.node).collect::<Vec<_>>());
                }
                nodes
            };
            for ((kinds, query), found) in kinds.iter().zip(&mut found) {
                let nodes = super::nodes_of_kinds(root, kinds);
                assert_eq!(nodes, matches(query).concat(), "{kinds:?} in {sql}");
                *found += nodes.len();
            }
            let mut targets = vec![];
            for clause in super::nodes_of_kinds(root, &["returning"]) {
                for target in super::returning_aliases::targets(clause) {
                    targets.push(vec![target, clause]);
                }
            }
            assert_eq!(targets, matches(&returning), "{sql}");
            found[3] += targets.len();
            texts += 1;
        };

        let version = pgls_postgres_regress::versions().pop().unwrap();
        for file in version.files() {
            let statements: Vec<&str> = file.statements.iter().map(|s| file.sql(s)).collect();
            for (i, sql) in statements.iter().enumerate() {
                check(sql);
                if !sql.to_lowercase().contains("returning") || sql.len() > 1_000 {
                    continue;
                }
                for (at, _) in sql.char_indices().step_by(3) {
                    check(&sql[..at]);
                }
                let words: Vec<&str> = sql.split(' ').collect();
                for missing in 0..words.len() {
                    check(
                        &[&words[..missing], &words[missing + 1..]]
                            .concat()
                            .join(" "),
                    );
                }
                if let Some(next) = statements.get(i + 1) {
                    check(&format!("{sql}\n{next}"));
                }
            }
        }
        println!("{texts} texts, {found:?} nodes");
        assert!(texts > 50_000, "{texts} texts");
        assert!(found.iter().all(|found| *found > 5_000), "{found:?} nodes");
    }

    #[test]
    fn all_queries_compile() {
        assert!(super::compile_queries());
    }

    #[test]
    fn queries_compile_one_by_one() {
        let compiled = (0..)
            .take_while(|index| super::compile_query(*index))
            .count();
        assert_eq!(compiled, super::COMPILERS.len());
    }

    #[test]
    fn finds_all_table_aliases() {
        let sql = r#"
select
  *
from
  (
    select
      something
    from
      public.cool_table pu
      join private.cool_tableau pr on pu.id = pr.id
    where
      x = '123'
    union
    select
      something_else
    from
      another_table puat
      inner join private.another_tableau prat on puat.id = prat.id
    union
    select
      x,
      y
    from
      public.get_something_cool ()
  ) as cool
   join users u on u.id = cool.something
where
  col = 17;
"#;

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();

        let tree = parser.parse(sql, None).unwrap();

        let mut executor = TreeSitterQueriesExecutor::new(tree.root_node(), sql);

        executor.add_query_results::<TableAliasMatch>();

        let results: Vec<&TableAliasMatch> = executor
            .get_iter(None)
            .filter_map(|q| q.try_into().ok())
            .collect();

        assert_eq!(results[0].get_schema(sql), Some("public".into()));
        assert_eq!(results[0].get_table(sql), "cool_table");
        assert_eq!(results[0].get_alias(sql), "pu");

        assert_eq!(results[1].get_schema(sql), Some("private".into()));
        assert_eq!(results[1].get_table(sql), "cool_tableau");
        assert_eq!(results[1].get_alias(sql), "pr");

        assert_eq!(results[2].get_schema(sql), None);
        assert_eq!(results[2].get_table(sql), "another_table");
        assert_eq!(results[2].get_alias(sql), "puat");

        assert_eq!(results[3].get_schema(sql), Some("private".into()));
        assert_eq!(results[3].get_table(sql), "another_tableau");
        assert_eq!(results[3].get_alias(sql), "prat");

        assert_eq!(results[4].get_schema(sql), None);
        assert_eq!(results[4].get_table(sql), "users");
        assert_eq!(results[4].get_alias(sql), "u");
    }

    #[test]
    fn finds_all_relations_and_ignores_functions() {
        let sql = r#"
select
  *
from
  (
    select
      something
    from
      public.cool_table pu
      join private.cool_tableau pr on pu.id = pr.id
    where
      x = '123'
    union
    select
      something_else
    from
      another_table puat
      inner join private.another_tableau prat on puat.id = prat.id
    union
    select
      x,
      y
    from
      public.get_something_cool ()
  )
where
  col = 17;
"#;

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();

        let tree = parser.parse(sql, None).unwrap();

        let mut executor = TreeSitterQueriesExecutor::new(tree.root_node(), sql);

        executor.add_query_results::<RelationMatch>();

        let results: Vec<&RelationMatch> = executor
            .get_iter(None)
            .filter_map(|q| q.try_into().ok())
            .collect();

        assert_eq!(results[0].get_schema(sql), Some("public".into()));
        assert_eq!(results[0].get_table(sql), "cool_table");

        assert_eq!(results[1].get_schema(sql), Some("private".into()));
        assert_eq!(results[1].get_table(sql), "cool_tableau");

        assert_eq!(results[2].get_schema(sql), None);
        assert_eq!(results[2].get_table(sql), "another_table");

        assert_eq!(results[3].get_schema(sql), Some("private".into()));
        assert_eq!(results[3].get_table(sql), "another_tableau");

        // we have exhausted the matches: function invocations are ignored.
        assert!(results.len() == 4);
    }

    #[test]
    fn only_considers_nodes_in_requested_range() {
        let sql = r#"
select
  *
from (
    select *
    from (
      select *
      from private.something
    ) as sq2
    join private.tableau pt1
    on sq2.id = pt1.id
  ) as sq1
join private.table pt
on sq1.id = pt.id;
"#;

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();

        let tree = parser.parse(sql, None).unwrap();

        // trust me bro
        let range = {
            let mut cursor = tree.root_node().walk();
            cursor.goto_first_child(); // statement
            cursor.goto_first_child(); // select
            cursor.goto_next_sibling(); // from
            cursor.goto_first_child(); // keyword_from
            cursor.goto_next_sibling(); // relation
            cursor.goto_first_child(); // subquery (1)
            cursor.goto_first_child(); // "("
            cursor.goto_next_sibling(); // select
            cursor.goto_next_sibling(); // from
            cursor.goto_first_child(); // keyword_from
            cursor.goto_next_sibling(); // relation
            cursor.goto_first_child(); // subquery (2)
            cursor.node().range()
        };

        let mut executor = TreeSitterQueriesExecutor::new(tree.root_node(), sql);

        executor.add_query_results::<RelationMatch>();

        let results: Vec<&RelationMatch> = executor
            .get_iter(Some(&range))
            .filter_map(|q| q.try_into().ok())
            .collect();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].get_schema(sql), Some("private".into()));
        assert_eq!(results[0].get_table(sql), "something");
    }

    /// Skipping the results outside the range used to recurse once per result, which
    /// overflowed the stack on long statements.
    #[test]
    fn skips_many_results_outside_the_range() {
        let tables: Vec<_> = (0..50_000).map(|i| format!("t{i}")).collect();
        let sql = format!("select * from {};", tables.join(", "));

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(&sql, None).unwrap();

        // The last table.
        let start = sql.rfind("t49999").unwrap();
        let node = tree
            .root_node()
            .descendant_for_byte_range(start, start + "t49999".len())
            .unwrap();
        let range = node.range();

        let mut executor = TreeSitterQueriesExecutor::new(tree.root_node(), &sql);
        executor.add_query_results::<RelationMatch>();

        // On a thread with the 2 MiB stack of the language server's tokio workers.
        let tables = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(2 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    executor
                        .get_iter(Some(&range))
                        .filter_map(|q| <&RelationMatch>::try_from(q).ok())
                        .map(|relation| relation.get_table(&sql))
                        .collect::<Vec<_>>()
                })
                .unwrap()
                .join()
                .unwrap()
        });
        assert_eq!(tables, ["t49999"]);
    }

    #[test]
    fn extracts_parameters() {
        let sql = r#"select v_test + fn_name.custom_type.v_test2 + $3 + custom_type.v_test3;"#;

        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
            .unwrap();

        let tree = parser.parse(sql, None).unwrap();

        let mut executor = TreeSitterQueriesExecutor::new(tree.root_node(), sql);

        executor.add_query_results::<ParameterMatch>();

        let results: Vec<&ParameterMatch> = executor
            .get_iter(None)
            .filter_map(|q| q.try_into().ok())
            .collect();

        assert_eq!(results.len(), 4);

        assert_eq!(results[0].get_path(sql), "v_test");

        assert_eq!(results[1].get_path(sql), "fn_name.custom_type.v_test2");

        assert_eq!(results[2].get_path(sql), "$3");

        assert_eq!(results[3].get_path(sql), "custom_type.v_test3");
    }
}

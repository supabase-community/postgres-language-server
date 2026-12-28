//! What libpg_query's PL/pgSQL compiler makes of a body, which it compiles without a catalog,
//! see [`PlpgsqlCompiled`].

use std::collections::{HashMap, HashSet};

use pgls_query::protobuf::{PLpgSqlFunction, TypeName};
use pgls_query::{Error, Identifier, NodeEnum, RecordVariableError, UnknownTypes};
use pgls_statement_splitter::plpgsql::{
    PlpgsqlDeclaration, PlpgsqlDeclarationKind, PlpgsqlPieceKind, PlpgsqlSplit,
    PlpgsqlStatementKind,
};
use pgls_text_size::TextRange;

/// What libpg_query's PL/pgSQL compiler ([`pgls_query::parse_plpgsql`]) makes of the statement
/// of a [`PlpgsqlBody`](crate::plpgsql_body::PlpgsqlBody), a `CREATE FUNCTION`,
/// `CREATE PROCEDURE` or `DO`, see [`Self::of`]. libpg_query has no catalog, so it fails on some
/// functions that Postgres accepts: they are compiled again with variables of unknown type, and
/// the errors that remain and Postgres may not raise are told apart from the others.
#[derive(Debug)]
pub enum PlpgsqlCompiled {
    /// The parse tree of the function, maybe with variables of unknown type. Boxed: the tree is
    /// much larger than an error.
    Function(Box<PLpgSqlFunction>),
    /// An error that libpg_query reports only because it compiles without a catalog: the
    /// function may be valid, but there is no tree, see
    /// [`Self::is_false_positive_without_catalog`]. Also [`Error::TooDeep`]: the function
    /// compiles, but its tree is too deep to read.
    RejectedWithoutCatalog(Error),
    /// An error that Postgres reports too.
    Rejected(Error),
}

/// What the text of a PL/pgSQL function tells about its variables without a catalog, see
/// [`PlpgsqlCompiled::is_false_positive_without_catalog`].
struct FunctionVariables<'b> {
    /// The name of each parameter, and whether its type is `record` or `pg_catalog.record`.
    parameters: Vec<(String, bool)>,
    body: &'b str,
    split: &'b PlpgsqlSplit,
}

impl PlpgsqlCompiled {
    /// The parse tree of the PL/pgSQL function of `stmt`, whose text is `sql` and whose body is
    /// `body`, split into `split`, see [`pgls_query::parse_plpgsql`]. A function with a
    /// parameter, result or variable of a type that libpg_query can't compile without a catalog
    /// ([`Error::needs_catalog`]), like `auth.users` or an array of an enum, is compiled again
    /// with variables of unknown type instead, which have the type as written and no OID, like
    /// those of `%TYPE`, or are records of unknown type where the body assigns their fields,
    /// like `u.id := 1`. If that fails too, the error of the statement as written stands, and
    /// [`Self::is_false_positive_without_catalog`] tells whether Postgres may not raise it.
    ///
    /// Cost: one compilation for a statement that compiles. Else, for an error that
    /// [`Error::needs_catalog`], a copy of `stmt`, a parse of each type the body declares that
    /// may need a catalog ([`TypeName::needs_catalog_as_written`]), a pass over the targets of
    /// the body ([`FunctionVariables::with_assigned_fields`]), a deparse and a second
    /// compilation; for an error about a record variable, a parse of each declared type with
    /// `record` in it. The body is split once, by the caller.
    pub(crate) fn of(stmt: &NodeEnum, sql: &str, body: &str, split: &PlpgsqlSplit) -> Self {
        let error = match pgls_query::parse_plpgsql(sql) {
            Ok(result) => match Self::single(result.into_functions()) {
                Some(function) => return Self::Function(Box::new(function)),
                None => Error::Parse("libpg_query compiled no single function".to_owned()),
            },
            Err(error) => error,
        };
        if error.needs_catalog()
            && let Some(function) = Self::with_unknown_types(stmt, body, split)
        {
            return Self::Function(Box::new(function));
        }
        if error.is_too_deep() || Self::is_false_positive_without_catalog(stmt, body, split, &error)
        {
            Self::RejectedWithoutCatalog(error)
        } else {
            Self::Rejected(error)
        }
    }

    /// The one function of `functions`, which libpg_query compiled of one statement.
    fn single(mut functions: Vec<PLpgSqlFunction>) -> Option<PLpgSqlFunction> {
        let function = functions.pop()?;
        functions.is_empty().then_some(function)
    }

    /// Compiles the PL/pgSQL function of `stmt` with the types that libpg_query can't compile
    /// replaced ([`UnknownTypes::replace`]), and gives its variables the types as written
    /// ([`UnknownTypes::restore`]). `None` if there is no such type, or libpg_query still
    /// fails, so that the error of the statement as written stands.
    fn with_unknown_types(
        stmt: &NodeEnum,
        body: &str,
        split: &PlpgsqlSplit,
    ) -> Option<PLpgSqlFunction> {
        let rows = FunctionVariables::of(stmt, body, split)?.with_assigned_fields();
        let declared_types = Self::unknown_declared_types(body, split, &rows);
        let mut stmt = stmt.clone();
        let replaced = UnknownTypes::replace(&mut stmt, declared_types, &rows);
        if replaced.is_empty() {
            return None;
        }
        let result = pgls_query::parse_plpgsql(&stmt.deparse().ok()?).ok()?;
        let mut function = Self::single(result.into_functions())?;
        replaced.restore(&mut function).then_some(function)
    }

    /// The types of the variables and cursor arguments that `body`, split into `split`,
    /// declares and libpg_query can't compile without a catalog, in order, each by its range in
    /// `body`, as written and whether the variable is one of `rows`, whose fields the body
    /// assigns, and not an array: an array of `%TYPE` or `%ROWTYPE`, which has no OID to find an
    /// array type of ([`plpgsql_build_datatype_arrayof`]), a `%ROWTYPE` of `rows`, which
    /// libpg_query compiles as a scalar, or another type, see
    /// [`TypeName::needs_catalog_as_written`].
    ///
    /// [`plpgsql_build_datatype_arrayof`]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_pl_plpgsql_src_pl_comp.c#L1689
    fn unknown_declared_types(
        body: &str,
        split: &PlpgsqlSplit,
        rows: &HashSet<String>,
    ) -> Vec<(TextRange, String, bool)> {
        let text = |range: TextRange| body.get(std::ops::Range::<usize>::from(range));
        split
            .declarations
            .iter()
            .filter(|declaration| {
                matches!(
                    declaration.kind,
                    PlpgsqlDeclarationKind::Variable | PlpgsqlDeclarationKind::CursorArgument
                )
            })
            .filter_map(|declaration| {
                let range = declaration.data_type?;
                let written = text(range)?;
                let row = declaration.kind == PlpgsqlDeclarationKind::Variable
                    && rows.contains(&Identifier::new(text(declaration.name)?).name());
                match declaration.percent_type {
                    Some(percent_type) if percent_type.end() < range.end() => {
                        Some((range, written.to_owned(), false))
                    }
                    Some(percent_type) => (row
                        && text(percent_type)?.eq_ignore_ascii_case("rowtype"))
                    .then(|| (range, written.to_owned(), true)),
                    None => {
                        let written = TypeName::needs_catalog_as_written(written)?;
                        let row = row && !written.ends_with(']');
                        Some((range, written, row))
                    }
                }
            })
            .collect()
    }

    /// Whether libpg_query reports `error` on a function that may be valid, because it compiles
    /// it without a catalog: [`Error::needs_catalog`], or an error about a record variable
    /// ([`Error::record_variable`]) whose variable isn't certainly a record, see
    /// [`FunctionVariables::any_record`].
    fn is_false_positive_without_catalog(
        stmt: &NodeEnum,
        body: &str,
        split: &PlpgsqlSplit,
        error: &Error,
    ) -> bool {
        if error.needs_catalog() {
            return true;
        }
        let Some(record_variable) = error.record_variable() else {
            return false;
        };
        !FunctionVariables::of(stmt, body, split).is_some_and(|variables| {
            let names = match record_variable {
                RecordVariableError::IntoList => variables.heads_of_into_lists().collect(),
                RecordVariableError::NotScalar(name) => HashSet::from([name.to_owned()]),
            };
            variables.any_record(&names)
        })
    }
}

impl<'b> FunctionVariables<'b> {
    /// The variables of the function that `stmt` creates, or of the `DO` block it is, which has
    /// no parameters, whose body is `body`, split into `split`. `None` for other statements.
    fn of(stmt: &NodeEnum, body: &'b str, split: &'b PlpgsqlSplit) -> Option<Self> {
        let parameters = match stmt {
            NodeEnum::CreateFunctionStmt(create_fn) => create_fn
                .parameters
                .iter()
                .filter_map(|parameter| match parameter.node.as_ref()? {
                    NodeEnum::FunctionParameter(parameter) => Some(parameter),
                    _ => None,
                })
                .map(|parameter| {
                    let is_record = parameter.arg_type.as_ref().is_some_and(TypeName::is_record);
                    (parameter.name.clone(), is_record)
                })
                .collect(),
            NodeEnum::DoStmt(_) => Vec::new(),
            _ => return None,
        };
        Some(Self {
            parameters,
            body,
            split,
        })
    }

    fn text(&self, range: TextRange) -> &str {
        self.body
            .get(std::ops::Range::<usize>::from(range))
            .unwrap_or_default()
    }

    /// The names before the field in the targets that assign a field, like `u` of
    /// `u.id := 1` and `b` and `u` of `SELECT 1 INTO b.u.id`: a variable or parameter whose
    /// fields the body assigns, or the label of its block. Postgres accepts such an assignment
    /// only to a record ([`plpgsql_parse_dblword`]).
    ///
    /// Cost: O(pieces + targets of the body).
    ///
    /// [`plpgsql_parse_dblword`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1385-L1407
    fn with_assigned_fields(&self) -> HashSet<String> {
        let pieces = &self.split.pieces;
        let assignments = pieces
            .iter()
            .filter(|piece| {
                piece.kind == PlpgsqlPieceKind::Target
                    && piece
                        .parent
                        .and_then(|parent| pieces.get(parent))
                        .is_some_and(|parent| {
                            parent.kind == PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Assign)
                        })
            })
            .map(|piece| piece.range);
        let targets = self.split.targets.iter().map(|target| target.name);
        assignments
            .chain(targets)
            .filter_map(|target| {
                let mut names = Identifier::split_names(self.text(target))?;
                names.pop();
                Some(names)
            })
            .flatten()
            .collect()
    }
    /// The variables that start an `INTO` list of more than one variable, like `r` in
    /// `SELECT 1, 2 INTO STRICT r, x`, with their fields, like `block.r`: those whose target
    /// goes on after them.
    fn heads_of_into_lists(&self) -> impl Iterator<Item = String> + '_ {
        let targets = &self.split.targets;
        let piece_at = |index: Option<usize>| {
            index
                .and_then(|index| targets.get(index))
                .map(|target| target.piece)
        };
        targets
            .iter()
            .enumerate()
            .filter(move |&(index, target)| {
                piece_at(index.checked_sub(1)) != Some(target.piece)
                    && piece_at(Some(index + 1)) == Some(target.piece)
            })
            .map(|(_, target)| Identifier::new(self.text(target.name)).name())
    }

    /// Whether `declaration` is a variable of type `record`, `pg_catalog.record` or a
    /// `%ROWTYPE`.
    fn declares_record(&self, declaration: &PlpgsqlDeclaration) -> bool {
        let Some(data_type) = declaration.data_type else {
            return false;
        };
        declaration.kind == PlpgsqlDeclarationKind::Variable
            && match declaration.percent_type {
                Some(percent_type) => {
                    percent_type.end() == data_type.end()
                        && self.text(percent_type).eq_ignore_ascii_case("rowtype")
                }
                // Only a text with `record` in it can name the type.
                None => {
                    let text = self.text(data_type);
                    text.to_ascii_lowercase().contains("record")
                        && TypeName::parse(text).is_some_and(|type_name| type_name.is_record())
                }
            }
    }

    /// Whether Postgres reads one of the variables `names` as a record, like libpg_query reads
    /// it: it is declared, and every parameter and variable of the name is a `record` or a
    /// `%ROWTYPE`. A variable of a type like `mood` may be a scalar enum or a composite type,
    /// which only the catalog tells, and a variable of the same name in another block may be the
    /// one meant.
    ///
    /// Cost: O(parameters + declarations), and a parse of the type of each declaration of one of
    /// the names with `record` in it.
    fn any_record(&self, names: &HashSet<String>) -> bool {
        // Whether every declaration of the name so far is a record.
        let mut records: HashMap<String, bool> = HashMap::new();
        for (name, is_record) in &self.parameters {
            if names.contains(name) {
                *records.entry(name.clone()).or_insert(true) &= *is_record;
            }
        }
        for declaration in &self.split.declarations {
            let name = Identifier::new(self.text(declaration.name)).name();
            if names.contains(&name) {
                let is_record = records.entry(name).or_insert(true);
                *is_record = *is_record && self.declares_record(declaration);
            }
        }
        records.values().any(|is_record| *is_record)
    }
}

#[cfg(test)]
mod tests {
    use pgls_query::protobuf::{
        PLpgSqlFunction, PLpgSqlStmt, PLpgSqlTypeType, p_lpg_sql_datum::Node as Datum,
    };

    use super::PlpgsqlCompiled;
    use crate::plpgsql_body::PlpgsqlBody;

    /// What libpg_query makes of the one statement of `sql`.
    fn compile(sql: &str) -> PlpgsqlCompiled {
        let ast = pgls_query::parse(sql).unwrap().into_root().unwrap();
        PlpgsqlBody::of(&ast, sql)
            .expect("a PL/pgSQL body")
            .into_compiled()
    }

    /// The function of `sql`.
    fn function(sql: &str) -> PLpgSqlFunction {
        match compile(sql) {
            PlpgsqlCompiled::Function(function) => *function,
            compiled => panic!("{sql}: {compiled:?}"),
        }
    }

    /// The variables of `function` with the name and OID of their type.
    fn types(function: &PLpgSqlFunction) -> Vec<(&str, &str, u32)> {
        function
            .datums
            .iter()
            .filter_map(|datum| match &datum.node {
                Some(Datum::Var(var)) => {
                    let datatype = var.datatype.as_ref()?;
                    Some((
                        var.refname.as_str(),
                        datatype.typname.as_str(),
                        datatype.typoid,
                    ))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn parameters_of_unknown_types() {
        let function = function(
            "create function f(a int, u auth.users, roles my_enum[], out n users.id%type, public.thing[])
            language plpgsql as $$ begin n := a; end $$",
        );
        assert_eq!(
            types(&function),
            [
                ("a", "int4", 23),
                ("u", "auth.users", 0),
                ("roles", "my_enum[]", 0),
                ("n", "users.id%TYPE", 0),
                ("$5", "public.thing[]", 0),
                ("found", "bool", 16),
            ]
        );
        let Some(Datum::Var(u)) = &function.datums[1].node else {
            panic!("{function:#?}");
        };
        // Like libpg_query's `%TYPE` variables.
        assert_eq!(
            u.datatype.as_ref().unwrap().ttype(),
            PLpgSqlTypeType::PlpgsqlTtypeScalar
        );
    }

    #[test]
    fn results_of_unknown_types() {
        for (sql, set) in [
            (
                "create function f() returns setof auth.users language plpgsql as $$ begin return next null; end $$",
                true,
            ),
            (
                "create function f() returns my_enum[] language plpgsql as $$ begin return '{}'; end $$",
                false,
            ),
        ] {
            let function = function(sql);
            assert_eq!(function.fn_rettype, 0, "{sql}");
            assert_eq!(function.fn_retset, set, "{sql}");
        }
        // The columns of a table are parameters.
        let function = function(
            "create function f() returns table (u auth.users, n int) language plpgsql as $$ begin end $$",
        );
        assert_eq!(
            types(&function),
            [
                ("u", "auth.users", 0),
                ("n", "int4", 23),
                ("found", "bool", 16)
            ]
        );
        // libpg_query reads an unknown type in `public` as `record`, which a function can return.
        let function = self::function(
            "create function f() returns my_type language plpgsql as $$ begin return null; end $$",
        );
        assert_eq!(function.fn_rettype, 2249);
    }

    #[test]
    fn variadic_parameters() {
        let function = function(
            "create function f(variadic xs int[]) returns int language plpgsql as $$ begin return xs[1]; end $$",
        );
        // The type of a `VARIADIC` parameter is known.
        assert_eq!(
            types(&function),
            [("xs", "_int4", 1007), ("found", "bool", 16)]
        );
    }

    #[test]
    fn declarations_of_unknown_types() {
        let sql = "create function f() returns void language plpgsql as $$
            declare
              u auth.users;
              c constant \"Auth\".\"Users\" not null := null;
              roles my_enum[] := '{}';
              ids users.id%type array;
              -- auth.users is a comment
              t text[];
              m my_type;
              k cursor (a auth.users, b int) for select a, b;
            begin
              declare
                v auth.
                  users;
              begin
                select u, v into u, v;
              end;
            end $$";
        let function = function(sql);
        assert_eq!(
            types(&function),
            [
                ("found", "bool", 16),
                ("u", "auth.users", 0),
                ("c", "Auth.Users", 0),
                ("roles", "my_enum[]", 0),
                ("ids", "users.id%type array", 0),
                ("t", "_text", 1009),
                ("a", "auth.users", 0),
                ("b", "int4", 23),
                ("k", "refcursor", 1790),
                ("v", "auth.users", 0),
            ]
        );
        // libpg_query reads an unknown type in `public` as `record`.
        assert!(
            function
                .datums
                .iter()
                .any(|datum| matches!(&datum.node, Some(Datum::Rec(rec)) if rec.refname == "m"))
        );
        // The lines don't move, nor does the text of the expressions.
        let lines: Vec<_> = function.datums.iter().map(|datum| datum.lineno()).collect();
        // The cursor's arguments and the `INTO` targets are rows too.
        assert_eq!(
            lines,
            [0, 3, 4, 5, 6, 8, 9, 10, 10, 10, 10, 13, 16].map(Some)
        );
        let statements: Vec<_> = function.statements().map(PLpgSqlStmt::lineno).collect();
        // A block is on the line of its `BEGIN`, the `RETURN` PL/pgSQL adds on none.
        assert_eq!(statements, [15, 16, 0]);
        let expressions: Vec<_> = function
            .expressions()
            .map(|expr| expr.query.as_str())
            .collect();
        assert_eq!(expressions, ["null", "'{}'", "select a, b", "select u, v"]);
    }

    #[test]
    fn rows_of_unknown_types_whose_fields_are_assigned() {
        let records = |function: &PLpgSqlFunction| -> Vec<(String, Vec<String>)> {
            let datums = &function.datums;
            datums
                .iter()
                .enumerate()
                .filter_map(|(dno, datum)| match &datum.node {
                    Some(Datum::Rec(rec)) => Some((
                        rec.refname.clone(),
                        datums
                            .iter()
                            .filter_map(|datum| match &datum.node {
                                Some(Datum::Recfield(field))
                                    if usize::try_from(field.recparentno) == Ok(dno) =>
                                {
                                    Some(field.fieldname.clone())
                                }
                                _ => None,
                            })
                            .collect(),
                    )),
                    _ => None,
                })
                .collect()
        };
        let record = |name: &str, fields: &[&str]| {
            (
                name.to_owned(),
                fields.iter().map(|&field| field.to_owned()).collect(),
            )
        };
        for (sql, expected) in [
            (
                "create function f() returns void language plpgsql as $$ declare u auth.users; begin u.id := 1; end $$",
                vec![record("u", &["id"])],
            ),
            (
                "create function f(u auth.users) returns void language plpgsql as $$ begin u.id := 1; end $$",
                vec![record("u", &["id"])],
            ),
            (
                "create function f() returns void language plpgsql as $$ declare u users%rowtype; begin u.id := 1; end $$",
                vec![record("u", &["id"])],
            ),
            (
                "do $$ <<b>> declare u auth.users; begin select 1, 'a' into b.u.id, u.email; end $$",
                vec![record("u", &["id", "email"])],
            ),
        ] {
            assert_eq!(records(&function(sql)), expected, "{sql}");
        }
        // Only those whose fields are assigned.
        let function = function(
            "create function f(a auth.users, b auth.users) returns void language plpgsql as $$
            declare
              c auth.users;
              d auth.users;
              e users%rowtype;
            begin
              b.id := 1;
              d.id := 1;
            end $$",
        );
        assert_eq!(
            records(&function),
            [record("b", &["id"]), record("d", &["id"])]
        );
        assert_eq!(
            types(&function),
            [
                ("a", "auth.users", 0),
                ("found", "bool", 16),
                ("c", "auth.users", 0),
                ("e", "users%rowtype", 0),
            ]
        );
        // The lines don't move. Fields have none.
        let lines: Vec<_> = function.datums.iter().map(|datum| datum.lineno()).collect();
        assert_eq!(
            lines,
            [
                Some(0),
                Some(0),
                Some(0),
                Some(3),
                Some(4),
                Some(5),
                None,
                None
            ]
        );
    }

    #[test]
    fn do_blocks_and_escaped_bodies() {
        let function = function(
            "do 'declare u auth.users; n text := ''it''''s''; begin raise notice ''%'', n; end'",
        );
        assert_eq!(
            types(&function),
            [
                ("found", "bool", 16),
                ("u", "auth.users", 0),
                ("n", "text", 25)
            ]
        );
        let function = self::function(
            "create function f(u auth.users) returns void language plpgsql as $$ begin end $$",
        );
        assert_eq!(types(&function)[0], ("u", "auth.users", 0));
        let function = self::function("do $$ declare r my_type[]; begin end $$");
        assert_eq!(types(&function)[1], ("r", "my_type[]", 0));
    }

    #[test]
    fn keeps_errors_of_postgres() {
        for sql in [
            // A syntax error after the type.
            "create function f(u auth.users) returns void language plpgsql as $$ begin retur 1; end $$",
            // Postgres rejects an array of `record`.
            "create function f(r record[]) returns void language plpgsql as $$ begin end $$",
        ] {
            // The error of the function as written, which only libpg_query raises.
            let compiled = compile(sql);
            assert!(
                matches!(&compiled, PlpgsqlCompiled::RejectedWithoutCatalog(error) if error.needs_catalog()),
                "{sql}: {compiled:?}"
            );
        }
    }

    #[test]
    fn recognises_errors_on_functions_valid_without_a_catalog() {
        for input in [
            // A field of an array of unknown type, which Postgres rejects too, unless the label
            // `u` is meant.
            "create function f() returns void language plpgsql as $$ declare u auth.users[]; begin u.id := 1; end $$",
            // libpg_query reads `mood` as `record`.
            "create function f() returns void language plpgsql as $$ declare m mood; x int; begin select 'sad', 1 into m, x; end $$",
            "create function f() returns void language plpgsql as $$ declare m mood; x int; begin select 1, 'sad' into x, m; end $$",
            "create function f() returns void language plpgsql as $$ declare c cursor for select 1, 'sad'; m mood; x int; begin open c; fetch c into m, x; end $$",
            "create function f() returns void language plpgsql as $$ declare m mood; begin get diagnostics m = row_count; end $$",
            "create function f(m mood) returns void language plpgsql as $$ declare x int; begin select 'sad', 1 into m, x; end $$",
            // `m` may be the enum, which only the scopes tell.
            "create function f() returns void language plpgsql as $$ declare m mood; x int; begin select 'sad', 1 into m, x; declare m record; begin end; end $$",
            "do $$ declare m mood; x int; begin select 'sad', 1 into m, x; end $$",
        ] {
            let compiled = compile(input);
            assert!(
                matches!(compiled, PlpgsqlCompiled::RejectedWithoutCatalog(_)),
                "{input}: {compiled:?}"
            );
        }
    }

    #[test]
    fn recognises_record_variables_in_a_multiple_item_into_list() {
        for input in [
            "create function f() returns void language plpgsql as $$ declare r record; x int; begin select 1, 2 into r, x; end $$",
            "create function f() returns void language plpgsql as $$ declare r record; x int; begin select 1, 2 into x, r; end $$",
            "create function f() returns void language plpgsql as $$ declare r pg_catalog.record; x int; begin select 1, 2 into strict r, x; end $$",
            "create function f(r record) returns void language plpgsql as $$ declare x int; begin select 1, 2 into r, x; end $$",
            "create function f() returns void language plpgsql as $$ declare r record; begin get diagnostics r = row_count; end $$",
            "do $$ declare r record; x int; begin select 1, 2 into r, x; end $$",
        ] {
            let compiled = compile(input);
            assert!(
                matches!(compiled, PlpgsqlCompiled::Rejected(_)),
                "{input}: {compiled:?}"
            );
        }
    }
}

//! The types of PL/pgSQL functions that libpg_query can't compile without a catalog, see
//! [`TypeName::needs_catalog`], and the variables of unknown type that [`crate::parse_plpgsql`]
//! compiles instead.

use pgls_text_size::TextRange;

use crate::NodeEnum;
use crate::protobuf::{
    FunctionParameterMode, PLpgSqlFunction, PLpgSqlType, PLpgSqlTypeType, Token, TypeName,
    p_lpg_sql_datum::Node as Datum,
};

/// The type that replaces one libpg_query can't compile in a declaration of the body. PL/pgSQL
/// compiles `word%TYPE` without looking `word` up ([`plpgsql_parse_wordtype`]), to a variable of
/// unknown type: its type has no OID and the name `word%TYPE`.
///
/// [`plpgsql_parse_wordtype`]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_pl_plpgsql_src_pl_comp.c#L1268
const UNKNOWN_TYPE_WORD: &str = "pgls_unknown_type";

/// The name libpg_query gives the type of a variable declared with [`UNKNOWN_TYPE_WORD`].
const UNKNOWN_TYPE_NAME: &str = "pgls_unknown_type%TYPE";

/// What [`Self::replace`] replaced in a `CREATE FUNCTION` or `DO` statement, each with the type
/// as written.
#[derive(Debug, Default)]
pub(crate) struct UnknownTypes {
    /// The parameters whose type is replaced with `text`, by index and name.
    parameters: Vec<(usize, String, String)>,
    /// Whether the result type is replaced with `text`.
    result: bool,
    /// The declarations of the body whose type is replaced with `pgls_unknown_type%TYPE`, in
    /// order.
    declarations: Vec<String>,
    /// Whether a `VARIADIC` parameter is made an `IN` one.
    variadic: bool,
}

impl UnknownTypes {
    /// Replaces, in a PL/pgSQL `CREATE FUNCTION` or `DO` statement, the types that libpg_query
    /// can't compile without a catalog with ones it compiles the body the same with:
    ///
    /// - the type of a parameter, and the result type, with `text`, whose variable is a scalar
    ///   like that of any type but a composite one;
    /// - the type of a declaration of the body with `pgls_unknown_type%TYPE`, a scalar variable
    ///   of unknown type, like libpg_query's `%TYPE` and `%ROWTYPE` variables;
    /// - and `VARIADIC` with `IN`, since libpg_query finds no element type for any array.
    ///   PL/pgSQL compiles a `VARIADIC` parameter like an `IN` one ([`plpgsql_compile_callback`]).
    ///
    /// A replaced type takes the line breaks of the replaced text with it, so that every line of
    /// the body stays where it was.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L352-L355
    pub(crate) fn replace(stmt: &mut NodeEnum) -> Self {
        let mut replaced = Self::default();
        let language = match stmt {
            NodeEnum::CreateFunctionStmt(create_fn) => create_fn.option_value("language"),
            NodeEnum::DoStmt(stmt) => stmt.option_value("language"),
            _ => return replaced,
        };
        // libpg_query compiles PL/pgSQL only, the default language.
        if language.is_some_and(|language| language != "plpgsql") {
            return replaced;
        }
        if let NodeEnum::CreateFunctionStmt(create_fn) = stmt {
            for (index, parameter) in create_fn.parameters.iter_mut().enumerate() {
                let Some(NodeEnum::FunctionParameter(parameter)) = parameter.node.as_mut() else {
                    continue;
                };
                if parameter.mode() == FunctionParameterMode::FuncParamVariadic {
                    parameter.set_mode(FunctionParameterMode::FuncParamIn);
                    replaced.variadic = true;
                }
                if let Some(written) = parameter
                    .arg_type
                    .as_mut()
                    .and_then(TypeName::replace_with_text)
                {
                    replaced
                        .parameters
                        .push((index, parameter.name.clone(), written));
                }
            }
            replaced.result = create_fn
                .return_type
                .as_mut()
                .and_then(TypeName::replace_with_text)
                .is_some();
        }
        if let Some(body) = stmt.string_body_mut()
            && let Some(declarations) = Declarations::of(body)
        {
            let types = declarations.unknown_types();
            if !types.is_empty() {
                let mut replaced_body = String::with_capacity(body.len());
                let mut end = 0;
                for (range, written) in types {
                    let range = std::ops::Range::<usize>::from(range);
                    let (Some(before), Some(text)) =
                        (body.get(end..range.start), body.get(range.clone()))
                    else {
                        continue;
                    };
                    replaced_body.push_str(before);
                    replaced_body.push_str(UNKNOWN_TYPE_WORD);
                    replaced_body.push_str("%type ");
                    replaced_body.extend(text.matches('\n'));
                    end = range.end;
                    replaced.declarations.push(written);
                }
                replaced_body.push_str(body.get(end..).unwrap_or_default());
                *body = replaced_body;
            }
        }
        replaced
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.parameters.is_empty() && !self.result && self.declarations.is_empty() && !self.variadic
    }

    /// Gives the variables whose type [`Self::replace`] replaced the type as written, without an
    /// OID, like libpg_query's `%TYPE` variables, and the function no result type (OID 0). `false`
    /// if `function` doesn't have the variables of the replaced types, so that something else
    /// than a declaration was replaced.
    pub(crate) fn restore(&self, function: &mut PLpgSqlFunction) -> bool {
        let unknown = |written: &str| PLpgSqlType {
            typname: written.to_owned(),
            ttype: PLpgSqlTypeType::PlpgsqlTtypeScalar.into(),
            ..PLpgSqlType::default()
        };
        for (index, name, written) in &self.parameters {
            let Some(Datum::Var(var)) = function
                .datums
                .get_mut(*index)
                .and_then(|datum| datum.node.as_mut())
            else {
                return false;
            };
            // An unnamed parameter is `$n`.
            if var.refname != *name && var.refname != format!("${}", index + 1) {
                return false;
            }
            var.datatype = Some(unknown(written));
        }
        if self.result {
            function.fn_rettype = 0;
        }
        let mut declarations = self.declarations.iter();
        for datum in &mut function.datums {
            if let Some(Datum::Var(var)) = datum.node.as_mut()
                && var
                    .datatype
                    .as_ref()
                    .is_some_and(|datatype| datatype.typname == UNKNOWN_TYPE_NAME)
            {
                let Some(written) = declarations.next() else {
                    return false;
                };
                var.datatype = Some(unknown(written));
            }
        }
        declarations.next().is_none()
    }
}

/// The `DECLARE` sections of a PL/pgSQL body, read from its tokens like PL/pgSQL's grammar reads
/// them ([`decl_sect`]).
///
/// [`decl_sect`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L448
struct Declarations<'a> {
    body: &'a str,
    /// The tokens of the body without comments.
    tokens: Vec<(Token, TextRange)>,
}

impl<'a> Declarations<'a> {
    /// `None` if the body can't be scanned.
    fn of(body: &'a str) -> Option<Self> {
        let tokens = crate::scan(body)
            .ok()?
            .tokens
            .iter()
            .filter(|token| !matches!(token.token(), Token::SqlComment | Token::CComment))
            .map(|token| Some((token.token(), token.range()?)))
            .collect::<Option<_>>()?;
        Some(Self { body, tokens })
    }

    fn kind(&self, index: usize) -> Option<Token> {
        self.tokens.get(index).map(|(kind, _)| *kind)
    }

    fn text(&self, index: usize) -> &str {
        self.tokens
            .get(index)
            .and_then(|(_, range)| self.body.get(std::ops::Range::<usize>::from(*range)))
            .unwrap_or_default()
    }

    /// Whether the token at `index` is the unquoted word `word`, like a keyword of PL/pgSQL that
    /// isn't one of SQL.
    fn is_word(&self, index: usize, word: &str) -> bool {
        self.text(index).eq_ignore_ascii_case(word)
    }

    /// The index of the first token after the `;` at or after `index`.
    fn after_semicolon(&self, index: usize) -> usize {
        (index..self.tokens.len())
            .find(|&i| self.kind(i) == Some(Token::Ascii59))
            .map_or(self.tokens.len(), |i| i + 1)
    }

    /// The ranges of the types of the declarations that libpg_query can't compile without a
    /// catalog, in order, each with the type as written. A `DECLARE` starts a section where a
    /// statement can start: at the start of the body, after a `;`, a label, `BEGIN`, `THEN`,
    /// `ELSE` or `LOOP`.
    ///
    /// Cost: one pass over the tokens, and a parse of each type that isn't `%TYPE` or
    /// `%ROWTYPE`.
    fn unknown_types(&self) -> Vec<(TextRange, String)> {
        let mut types = Vec::new();
        let mut index = 0;
        while index < self.tokens.len() {
            let starts_statement =
                index
                    .checked_sub(1)
                    .is_none_or(|previous| match self.kind(previous) {
                        Some(Token::Ascii59 | Token::BeginP | Token::Then | Token::Else) => true,
                        Some(Token::Op) => self.text(previous) == ">>",
                        _ => self.is_word(previous, "loop"),
                    });
            index = if self.kind(index) == Some(Token::Declare) && starts_statement {
                self.section(index + 1, &mut types)
            } else {
                index + 1
            };
        }
        types
    }

    /// Reads the declarations from `index` to the `BEGIN` of the section and returns the index
    /// after it.
    fn section(&self, mut index: usize, types: &mut Vec<(TextRange, String)>) -> usize {
        while let Some(kind) = self.kind(index) {
            match kind {
                Token::BeginP => return index + 1,
                // PL/pgSQL allows a `DECLARE` among the declarations.
                Token::Declare => index += 1,
                _ => index = self.declaration(index, types),
            }
        }
        index
    }

    /// Reads the declaration of the variable whose name is at `index` and returns the index after
    /// its `;` ([`decl_statement`]).
    ///
    /// [`decl_statement`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L506
    fn declaration(&self, index: usize, types: &mut Vec<(TextRange, String)>) -> usize {
        let mut next = index + 1;
        if self.is_word(next, "alias") {
            return self.after_semicolon(next);
        }
        let cursor = (next..next + 3).find(|&i| self.kind(i) == Some(Token::Cursor));
        if let Some(cursor) = cursor
            && (next..cursor).all(|i| self.is_word(i, "no") || self.kind(i) == Some(Token::Scroll))
        {
            next = cursor + 1;
            if self.kind(next) == Some(Token::Ascii40) {
                // The arguments, `name type` each.
                loop {
                    let end = self.type_end(next + 2);
                    self.check(next + 2, end, types);
                    next = end;
                    if self.kind(next) != Some(Token::Ascii44) {
                        break;
                    }
                }
            }
            return self.after_semicolon(next);
        }
        if self.is_word(next, "constant") {
            next += 1;
        }
        let end = self.type_end(next);
        self.check(next, end, types);
        self.after_semicolon(end)
    }

    /// The index of the token after the type that starts at `index`, where [`read_datatype`]
    /// stops: at a `;`, `COLLATE`, `NOT`, `=`, `:=` or `DEFAULT`, or at a `,` or `)` outside
    /// parentheses, which end the argument of a cursor.
    ///
    /// [`read_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2867
    fn type_end(&self, mut index: usize) -> usize {
        let mut depth = 0_usize;
        while let Some(kind) = self.kind(index) {
            match kind {
                Token::Ascii59
                | Token::Collate
                | Token::Not
                | Token::Ascii61
                | Token::ColonEquals
                | Token::Default => break,
                Token::Ascii44 | Token::Ascii41 if depth == 0 => break,
                Token::Ascii40 => depth += 1,
                Token::Ascii41 => depth -= 1,
                _ => {}
            }
            index += 1;
        }
        index
    }

    /// Adds the type of the tokens from `start` to `end` if libpg_query can't compile it: an
    /// array of `word%TYPE` or `word%ROWTYPE`, which has no OID to find an array type of
    /// ([`plpgsql_build_datatype_arrayof`]), or a type that [`TypeName::needs_catalog`].
    ///
    /// [`plpgsql_build_datatype_arrayof`]: https://github.com/pganalyze/libpg_query/blob/18.1.0/src/postgres/src_pl_plpgsql_src_pl_comp.c#L1689
    fn check(&self, start: usize, end: usize, types: &mut Vec<(TextRange, String)>) {
        let (Some((_, first)), Some((_, last))) = (
            self.tokens.get(start),
            end.checked_sub(1).and_then(|i| self.tokens.get(i)),
        ) else {
            return;
        };
        if first.start() > last.start() {
            return;
        }
        let range = TextRange::new(first.start(), last.end());
        let Some(text) = self.body.get(std::ops::Range::<usize>::from(range)) else {
            return;
        };
        let percent = (start..end).find(|&i| self.kind(i) == Some(Token::Ascii37));
        let written = match percent {
            Some(percent) => (percent + 2 < end
                && (self.is_word(percent + 1, "type") || self.is_word(percent + 1, "rowtype")))
            .then(|| text.to_owned()),
            None => Self::type_name(text)
                .filter(TypeName::needs_catalog)
                .and_then(|type_name| type_name.to_name_string()),
        };
        if let Some(written) = written {
            types.push((range, written));
        }
    }

    /// The type `text` names, which [`parse_datatype`] reads like the type of a cast.
    ///
    /// [`parse_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3844
    fn type_name(text: &str) -> Option<TypeName> {
        let NodeEnum::SelectStmt(select) = crate::parse(&format!("select null::{text}"))
            .ok()?
            .into_root()?
        else {
            return None;
        };
        let [target] = select.target_list.as_slice() else {
            return None;
        };
        let Some(NodeEnum::ResTarget(target)) = target.node.as_ref() else {
            return None;
        };
        match target.val.as_deref()?.node.as_ref()? {
            NodeEnum::TypeCast(cast) => cast.type_name.clone(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::protobuf::{
        PLpgSqlFunction, PLpgSqlStmt, PLpgSqlTypeType, p_lpg_sql_datum::Node as Datum,
    };

    /// The one function of `sql`.
    fn function(sql: &str) -> PLpgSqlFunction {
        crate::parse_plpgsql(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .into_functions()
            .remove(0)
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
        let result = crate::parse_plpgsql(
            "create function f(u auth.users) returns void language plpgsql as $$ begin end $$;
            select 1;
            create function g() returns int language sql as 'select 1';
            do $$ declare r my_type[]; begin end $$;",
        )
        .unwrap();
        let functions = result.functions();
        assert_eq!(functions.len(), 3);
        assert_eq!(types(&functions[0])[0], ("u", "auth.users", 0));
        assert!(functions[1].action.is_none());
        assert_eq!(types(&functions[2])[1], ("r", "my_type[]", 0));
    }

    #[test]
    fn keeps_errors_of_postgres() {
        for sql in [
            // A syntax error after the type.
            "create function f(u auth.users) returns void language plpgsql as $$ begin retur 1; end $$",
            // Postgres rejects an array of `record`.
            "create function f(r record[]) returns void language plpgsql as $$ begin end $$",
        ] {
            let error = crate::parse_plpgsql(sql).unwrap_err();
            // The error of the function as written.
            assert!(
                error.is_false_positive_without_catalog(sql),
                "{sql}: {error}"
            );
        }
    }
}

//! Which variables of a PL/pgSQL function its body may read and which it assigns.
//!
//! PL/pgSQL assigns variables only in its own statements: an assignment, `INTO`, `FETCH`, `GET
//! DIAGNOSTICS`, a loop, `OPEN`, the `OUT` arguments of `CALL`, and the default value of a
//! declaration, so the assignments are those of the tree, but for `CALL`: which of its arguments
//! go to `OUT` parameters, PL/pgSQL only finds out when it first runs ([`make_callstmt_target`]),
//! so each variable of its arguments may be assigned. It reads them in the SQL of its
//! expressions, which Postgres parses when the statement first runs, with hooks that resolve names
//! to variables ([`resolve_column_ref`]), and in the statements that name a variable without an
//! expression, like `RETURN x`.
//!
//! A read is claimed wherever an expression may read the variable: a name in it is that of a
//! variable in scope, or of a parameter, or a `$n` names the parameter. An unqualified name reads
//! the innermost variable of that name, as Postgres resolves it, so a variable that the variable
//! of a `FOR` loop hides isn't read in the loop. A qualified name, like `outer.x`, may read any
//! variable of that name in scope. A name that is also a
//! column, a field or a function counts too, so the reads are a superset of Postgres' and a
//! variable that isn't read certainly isn't. Like plpgsql_check, the target of an assignment
//! isn't read by it unless its value or subscripts name it, and the text of dynamic SQL, which
//! can't see variables, reads none: only the expressions of `EXECUTE` and its `USING` do.
//! A name followed by a `.`, like `r` of `r.f`, may read a field of the variable, see
//! [`PlpgsqlUsage::field_reads`].
//!
//! [`make_callstmt_target`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2289
//! [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083

use pgls_query::Identifier;
use pgls_query::protobuf::{
    KeywordKind, PLpgSqlExpr, PLpgSqlFunction, Token, p_lpg_sql_stmt::Node as Stmt,
};
use rustc_hash::FxHashMap;

use crate::{FunctionContext, plpgsql::PlpgsqlName};

/// How many statements and declarations [`PlpgsqlUsage::of`] looks at at most. A body with this
/// many statements takes Postgres minutes to compile, so a walk that gets this far is broken.
const USAGE_STEPS_MAX: usize = 10_000_000;

/// The name of plpgsql_check's pragma function. A variable whose value is a pragma, like
/// `d int := plpgsql_check_pragma('disable:check')`, is a pragma's carrier, which plpgsql_check
/// counts as read ([`plpgsql_check_expr_as_rvalue_with_parser_setup_fatal`]).
///
/// [`plpgsql_check_expr_as_rvalue_with_parser_setup_fatal`]: https://github.com/okbob/plpgsql_check/blob/e4ac8784f36d9a5730dc014d75e222130c3e2441/src/check_expr.c#L2476
const PRAGMA_FUNCTION: &str = "plpgsql_check_pragma";

/// A statement of a PL/pgSQL function whose expressions may read a field of a variable, like
/// `r.f`, see [`PlpgsqlUsage::field_reads`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlFieldRead {
    /// The statement, by its index in [`PLpgSqlFunction::statements`].
    pub statement: usize,
    /// The variable, by its `dno`.
    pub datum: usize,
}

/// The default of a variable of a PL/pgSQL function that may read a field of a variable, like
/// `r.f` of `x int := r.f`, see [`PlpgsqlUsage::default_field_reads`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlpgsqlDefaultFieldRead {
    /// The variable whose default it is, by its `dno`.
    pub variable: usize,
    /// The variable whose field it may read, by its `dno`.
    pub datum: usize,
}

/// Which variables of a PL/pgSQL function its body may read and which it assigns, see the module
/// documentation. Indexed by `dno`, like [`PLpgSqlFunction::datums`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlpgsqlUsage {
    /// Whether an expression or statement may read the datum.
    read: Vec<bool>,
    /// Whether a statement or declaration assigns the datum.
    assigned: Vec<bool>,
    /// Whether the datum is in an argument of `CALL`, which may go to an `OUT` parameter.
    call_arguments: Vec<bool>,
    /// The variables whose fields the expressions of each statement may read, see
    /// [`Self::field_reads`].
    field_reads: Vec<PlpgsqlFieldRead>,
    /// The variables whose fields the defaults of variables may read, see
    /// [`Self::default_field_reads`].
    default_field_reads: Vec<PlpgsqlDefaultFieldRead>,
    /// Whether the body may read variables that can't be told: by a name that an `ALIAS FOR`
    /// gives to a variable, or in an expression that doesn't scan or whose names in scope aren't
    /// known.
    reads_unknown: bool,
    /// Whether every statement and declaration was looked at, see [`USAGE_STEPS_MAX`].
    complete: bool,
}

impl PlpgsqlUsage {
    /// The variables that `function` may read and assigns, with the names in scope at each of its
    /// expressions, `expressions` (see [`FunctionContext::plpgsql`]). An expression without its
    /// names may read any variable.
    ///
    /// Cost: one walk over the statements and a scan of each expression, O(body); each name
    /// looks up the variables of the blocks around it and the parameters.
    pub fn of(function: &PLpgSqlFunction, expressions: &[(&PLpgSqlExpr, FunctionContext)]) -> Self {
        let scopes: FxHashMap<*const PLpgSqlExpr, &FunctionContext> = expressions
            .iter()
            .map(|(expr, context)| (std::ptr::from_ref(*expr), context))
            .collect();
        let mut usage = Self {
            read: vec![false; function.datums.len()],
            assigned: vec![false; function.datums.len()],
            call_arguments: vec![false; function.datums.len()],
            field_reads: Vec::new(),
            default_field_reads: Vec::new(),
            reads_unknown: false,
            complete: true,
        };
        let mut steps = 0usize;
        // The variables whose fields an expression may read.
        let mut fields = Vec::new();
        for (dno, datum) in function.datums.iter().enumerate() {
            steps += 1;
            let default = datum.default_value();
            if default.is_some() {
                usage.assign(function, dno);
            }
            for expr in datum.expressions() {
                let target = default.is_some_and(|default| std::ptr::eq(default, expr));
                let reads =
                    usage.expression_reads(expr, &scopes, target.then_some(dno), &mut fields);
                if target {
                    fields.sort_unstable();
                    fields.dedup();
                    usage
                        .default_field_reads
                        .extend(fields.iter().map(|&datum| PlpgsqlDefaultFieldRead {
                            variable: dno,
                            datum,
                        }));
                }
                fields.clear();
                for dno in reads {
                    usage.read(function, dno);
                }
            }
        }
        for (index, stmt) in function.statements().enumerate() {
            steps += 1;
            if steps > USAGE_STEPS_MAX {
                tracing::warn!(
                    "stopped looking for the variables a PL/pgSQL function uses after {USAGE_STEPS_MAX} statements"
                );
                usage.complete = false;
                break;
            }
            for dno in stmt.targets() {
                usage.assign(function, dno);
            }
            for dno in stmt.variables_read() {
                usage.read(function, dno);
            }
            let target = match &stmt.node {
                Some(Stmt::StmtAssign(assign)) => usize::try_from(assign.varno).ok(),
                _ => None,
            };
            let is_call = matches!(stmt.node, Some(Stmt::StmtCall(_)));
            for expr in stmt.expressions() {
                for dno in usage.expression_reads(expr, &scopes, target, &mut fields) {
                    usage.read(function, dno);
                    if is_call {
                        Self::mark(&mut usage.call_arguments, function, dno);
                    }
                }
            }
            fields.sort_unstable();
            fields.dedup();
            usage
                .field_reads
                .extend(fields.drain(..).map(|datum| PlpgsqlFieldRead {
                    statement: index,
                    datum,
                }));
        }
        usage
    }

    /// The statements whose expressions may read a field of a variable, like `r` of `r.f`: an
    /// unqualified name of a variable followed by a `.`, in the order of the statements. A
    /// superset of Postgres' reads, like [`Self::may_be_read`]: the name may also be the label of
    /// an inner block, or `r.f` a table or function of the schema `r`. Not the defaults of the
    /// variables, see [`Self::default_field_reads`], and not where the names in scope aren't
    /// known.
    pub fn field_reads(&self) -> &[PlpgsqlFieldRead] {
        &self.field_reads
    }

    /// The defaults of variables that may read a field of a variable, like `r` of
    /// `x int := r.f`, like [`Self::field_reads`], in the order of the variables.
    pub fn default_field_reads(&self) -> &[PlpgsqlDefaultFieldRead] {
        &self.default_field_reads
    }

    /// Whether the body may read the datum `dno`.
    pub fn may_be_read(&self, dno: usize) -> bool {
        self.reads_unknown || !self.complete || self.read.get(dno).copied().unwrap_or(true)
    }

    /// Whether a statement or declaration assigns the datum `dno`.
    pub fn is_assigned(&self, dno: usize) -> bool {
        self.assigned.get(dno).copied().unwrap_or(false)
    }

    /// Whether the body may assign the datum `dno`: it does, a `CALL` may pass it to an `OUT`
    /// parameter, or not every statement was looked at.
    pub fn may_be_assigned(&self, dno: usize) -> bool {
        self.assigned.get(dno).copied().unwrap_or(true) || self.may_be_call_argument(dno)
    }

    /// Whether a `CALL` may pass the datum `dno` to an `OUT` parameter, which assigns it, or
    /// not every statement was looked at.
    pub fn may_be_call_argument(&self, dno: usize) -> bool {
        !self.complete || self.call_arguments.get(dno).copied().unwrap_or(true)
    }

    /// Marks the datum `dno` and its members as assigned, see [`PLpgSqlDatum::members`].
    ///
    /// [`PLpgSqlDatum::members`]: pgls_query::protobuf::PLpgSqlDatum::members
    fn assign(&mut self, function: &PLpgSqlFunction, dno: usize) {
        Self::mark(&mut self.assigned, function, dno);
    }

    /// Marks the datum `dno` and its members as read, see [`PLpgSqlDatum::members`].
    ///
    /// [`PLpgSqlDatum::members`]: pgls_query::protobuf::PLpgSqlDatum::members
    fn read(&mut self, function: &PLpgSqlFunction, dno: usize) {
        Self::mark(&mut self.read, function, dno);
    }

    /// Marks the datum `dno` and its members, one level deep: the fields of a row are variables
    /// and records, and the record of a field has no members.
    fn mark(marks: &mut [bool], function: &PLpgSqlFunction, dno: usize) {
        let members = function
            .datums
            .get(dno)
            .map(|datum| datum.members())
            .unwrap_or_default();
        for dno in std::iter::once(dno).chain(members) {
            if let Some(mark) = marks.get_mut(dno) {
                *mark = true;
            }
        }
    }

    /// The datums that `expr` may read. `target` is the variable that `expr` assigns: the target
    /// of an assignment, whose name isn't a read of it, or the variable whose default it is.
    /// Adds the variables whose fields it may read to `fields`, see [`Self::field_reads`].
    fn expression_reads(
        &mut self,
        expr: &PLpgSqlExpr,
        scopes: &FxHashMap<*const PLpgSqlExpr, &FunctionContext>,
        target: Option<usize>,
        fields: &mut Vec<usize>,
    ) -> Vec<usize> {
        let Some(context) = scopes.get(&std::ptr::from_ref(expr)) else {
            self.reads_unknown = true;
            return Vec::new();
        };
        // The target of an assignment `target := value` reads the variables of its subscripts,
        // like `i` of `a[i] := 0`.
        let texts = match expr.assignment() {
            Some((target, value)) => {
                let subscripts = target.find('[').and_then(|at| target.get(at..));
                vec![subscripts.unwrap_or_default(), value]
            }
            // An assignment that doesn't scan.
            None if expr.value().is_none() && !expr.is_statement() => {
                self.reads_unknown = true;
                return Vec::new();
            }
            None => vec![expr.query.as_str()],
        };
        let mut reads = Vec::new();
        let mut pragma = false;
        for text in texts {
            let Ok(scanned) = pgls_query::scan(text) else {
                self.reads_unknown = true;
                return reads;
            };
            let mut qualified = false;
            for (at, token) in scanned.tokens.iter().enumerate() {
                let after_dot = std::mem::replace(&mut qualified, token.token() == Token::Ascii46);
                let Some(token_text) = token.text(text) else {
                    continue;
                };
                if token.token() == Token::Param {
                    reads.extend(Self::parameter(token_text, context));
                    continue;
                }
                if token.token() != Token::Ident && token.keyword_kind() == KeywordKind::NoKeyword {
                    continue;
                }
                let name = Identifier::new(token_text).name();
                pragma |= name == PRAGMA_FUNCTION;
                reads.extend(
                    context
                        .params
                        .iter()
                        .enumerate()
                        .filter(|(_, param)| param.name.as_deref() == Some(name.as_str()))
                        .map(|(index, _)| index),
                );
                let Some(scope) = &context.plpgsql else {
                    continue;
                };
                if after_dot {
                    reads.extend(scope.variables_named(&name).map(|variable| variable.dno));
                    continue;
                }
                // The innermost variable of the name, or what an alias of the name names.
                match scope.lookup(&name) {
                    Some(PlpgsqlName::Variable(index)) => {
                        let dno = scope.variable(index).map(|variable| variable.dno);
                        if scanned
                            .tokens
                            .get(at + 1)
                            .is_some_and(|next| next.token() == Token::Ascii46)
                        {
                            fields.extend(dno);
                        }
                        reads.extend(dno);
                    }
                    Some(PlpgsqlName::Param(index)) => reads.push(index),
                    Some(PlpgsqlName::Alias) => self.reads_unknown = true,
                    None => {}
                }
            }
        }
        if pragma {
            reads.extend(target);
        }
        reads
    }

    /// The datum of the parameter `$n`, the n-th datum.
    fn parameter(text: &str, context: &FunctionContext) -> Option<usize> {
        text.strip_prefix('$')
            .and_then(|number| number.parse::<usize>().ok())
            .and_then(|number| number.checked_sub(1))
            .filter(|&index| index < context.params.len())
    }
}

#[cfg(test)]
mod tests {
    use pgls_query_ext::plpgsql_body::PlpgsqlBody;

    use super::PlpgsqlUsage;
    use crate::FunctionContext;

    /// The names of the declared variables of the one function of `sql` that the body may read,
    /// and of those it assigns.
    fn usage(sql: &str) -> (Vec<String>, Vec<String>) {
        let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&stmt, sql).unwrap();
        let function = body.function().unwrap();
        let expressions = FunctionContext::plpgsql(&stmt, &body, &[]).unwrap();
        let usage = PlpgsqlUsage::of(function, &expressions);
        let names = |used: &dyn Fn(usize) -> bool| {
            function
                .datums
                .iter()
                .enumerate()
                .filter(|&(dno, datum)| datum.name().is_some() && used(dno))
                .filter_map(|(_, datum)| datum.name().map(str::to_owned))
                // `found`, and the rows of `INTO a, b`, named `(unnamed row)`.
                .filter(|name| name != "found" && !name.starts_with('('))
                .collect::<Vec<_>>()
        };
        (
            names(&|dno| usage.may_be_read(dno)),
            names(&|dno| usage.is_assigned(dno)),
        )
    }

    #[test]
    fn reads_and_assignments() {
        let (read, assigned) = usage(
            "create function f(a int, b int, out c int) language plpgsql as $$
            declare
              x int := a;
              y int;
              z int;
              arr int[];
              i int;
            begin
              y := y + 1;
              z := 1;
              arr[i] := 2;
              c := $2;
            end $$",
        );
        // The `RETURN` that PL/pgSQL adds at the end returns `c`.
        assert_eq!(read, ["a", "b", "c", "y", "i"]);
        assert_eq!(assigned, ["c", "x", "y", "z", "arr"]);
    }

    #[test]
    fn field_reads_by_statement() {
        let sql = "create function f() returns int language plpgsql as $$
            declare
              r record;
              s record;
              x int;
            begin
              x := r.a;
              perform s;
              if r.a > s.b then
                x := 'r.a'::text::int;
              end if;
              r.a := x;
              return x;
            end $$";
        let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&stmt, sql).unwrap();
        let function = body.function().unwrap();
        let expressions = FunctionContext::plpgsql(&stmt, &body, &[]).unwrap();
        let usage = PlpgsqlUsage::of(function, &expressions);
        let reads: Vec<_> = usage
            .field_reads()
            .iter()
            .map(|read| (read.statement, function.datums[read.datum].name().unwrap()))
            .collect();
        // Not the whole record `s`, the string `'r.a'`, nor the target of `r.a := x`.
        assert_eq!(reads, [(0, "r"), (2, "r"), (2, "s")]);
    }

    #[test]
    fn field_reads_by_default() {
        let sql = "create function f() returns int language plpgsql as $$
            declare
              r record;
              s record;
              x int := r.a + s.b;
              y int := r.a + 1;
              z text := 's.b';
            begin
              return x + y;
            end $$";
        let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&stmt, sql).unwrap();
        let function = body.function().unwrap();
        let expressions = FunctionContext::plpgsql(&stmt, &body, &[]).unwrap();
        let usage = PlpgsqlUsage::of(function, &expressions);
        let name = |dno: usize| function.datums[dno].name().unwrap();
        let reads: Vec<_> = usage
            .default_field_reads()
            .iter()
            .map(|read| (name(read.variable), name(read.datum)))
            .collect();
        // Not the string `'s.b'`, and none of the statements.
        assert_eq!(reads, [("x", "r"), ("x", "s"), ("y", "r")]);
        assert!(usage.field_reads().is_empty());
    }

    #[test]
    fn statements_without_expressions() {
        let (read, assigned) = usage(
            "create function f(p refcursor) returns int language plpgsql as $$
            declare
              n int;
              m int;
              r record;
              c cursor for select 1;
            begin
              select 1, 2 into n, m;
              fetch p into r;
              open c;
              get diagnostics n = row_count;
              return n;
            end $$",
        );
        // `RETURN n` names `n` without an expression, `FETCH` reads its cursor.
        assert_eq!(read, ["p", "n"]);
        assert_eq!(assigned, ["n", "m", "r", "c"]);
    }

    #[test]
    fn dynamic_sql_reads_only_its_expressions() {
        let (read, _) = usage(
            "create function f(t text) returns void language plpgsql as $$
            declare
              x int;
              y int;
            begin
              execute 'select x from ' || t using y;
            end $$",
        );
        assert_eq!(read, ["t", "y"]);
    }

    #[test]
    fn names_of_shadowed_variables_and_labels() {
        let (read, _) = usage(
            "create function f() returns int language plpgsql as $$
            <<blk>>
            declare x int;
            begin
              declare x int;
              begin
                return blk.x + 1;
              end;
            end $$",
        );
        // Either `x` may be read: the name of an inner variable may name an outer one.
        assert_eq!(read, ["x", "x"]);
        // `RETURN blk.x` names the outer `x` without an expression.
        let (read, _) = usage(
            "create function f() returns int language plpgsql as $$
            <<blk>>
            declare x int;
            begin
              declare y int;
              begin
                return blk.x;
              end;
            end $$",
        );
        assert_eq!(read, ["x"]);
    }

    #[test]
    fn aliases_read_their_target() {
        let (read, _) = usage(
            "create function f(int) returns int language plpgsql as $$
            declare
              a alias for $1;
              x int;
              b alias for x;
              c alias for b;
              unused int;
            begin
              return a + c;
            end $$",
        );
        assert_eq!(read, ["$1", "x"]);
    }

    #[test]
    fn aliases_are_names_of_their_block() {
        let (read, _) = usage(
            "create function f() returns int language plpgsql as $$
            declare
              x int;
              a int;
            begin
              declare a alias for x; begin return a; end;
            end $$",
        );
        assert_eq!(read, ["x"]);
    }

    #[test]
    fn loop_variables_hide_variables_of_their_name() {
        let (read, _) = usage(
            "create function f() returns setof int language plpgsql as $$
            <<blk>>
            declare
              i int;
              j int;
            begin
              for i in 1 .. 2 loop
                return next i;
              end loop;
              for j in 1 .. 2 loop
                return next blk.j + 1;
              end loop;
            end $$",
        );
        // The first loop's `i`, and a qualified `j` may be either.
        assert_eq!(read, ["j", "i", "j"]);
    }

    #[test]
    fn pragma_carriers_are_read() {
        let (read, _) = usage(
            "create function f() returns void language plpgsql as $$
            declare
              d int := plpgsql_check_pragma('disable:check');
            begin
            end $$",
        );
        assert_eq!(read, ["d"]);
    }

    /// Which arguments of `CALL` go to `OUT` parameters is only known at run time.
    #[test]
    fn call_arguments_may_be_assigned() {
        let sql = "create procedure p(out a int, out b int) language plpgsql as $$
            begin
              call q(a);
            end $$";
        let stmt = pgls_query::parse(sql).unwrap().into_root().unwrap();
        let body = PlpgsqlBody::of(&stmt, sql).unwrap();
        let function = body.function().unwrap();
        let expressions = FunctionContext::plpgsql(&stmt, &body, &[]).unwrap();
        let usage = PlpgsqlUsage::of(function, &expressions);
        assert!(!usage.is_assigned(0) && usage.may_be_assigned(0));
        assert!(!usage.may_be_assigned(1));
    }
}

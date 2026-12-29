use std::cell::{Cell, RefCell};

use crate::{LinterDiagnostic, LinterRule, LinterRuleContext, PlpgsqlFunctionContext, RuleScope};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::typing::Type;
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::NodeEnum;
use pgls_query::protobuf::{
    CreateFunctionStmt, FunctionParameterMode, Node, PLpgSqlExpr, PLpgSqlStmt, PLpgSqlStmtExecsql,
    SetOperation, p_lpg_sql_datum, p_lpg_sql_stmt::Node as Stmt,
};
use pgls_query_ext::plpgsql_flow::LastAssignment;
use pgls_resolve::{FunctionContext, Reference, ResolveParams};
use pgls_text_size::TextRange;

declare_lint_rule! {
    /// A parameter that a PL/pgSQL function concatenates into dynamic SQL without quoting it.
    ///
    /// `EXECUTE`, `FOR ... IN EXECUTE`, `OPEN ... FOR EXECUTE` and `RETURN QUERY EXECUTE` run the
    /// string they get as SQL. A string parameter, like one of type `text`, `varchar`, `char(n)`,
    /// `name`, `citext` or a domain over one of them, that is concatenated into it with `||`
    /// becomes SQL too: a caller who passes `users; drop table users` runs their own statement,
    /// in a `SECURITY DEFINER` function with the privileges of its owner. Quote the value with
    /// `quote_ident` for a name and `quote_literal` or `quote_nullable` for a value, use `format`
    /// with `%I` or `%L`, or better, pass a value with `USING`.
    ///
    /// The rule reports a parameter or variable that is an operand of the `||` operators that
    /// build the query, an argument that `format` inserts with `%s`, or the whole query, also
    /// through `upper`, `lower`, `concat`, `concat_ws`, `COALESCE`, `GREATEST`, `LEAST`, the
    /// results of `CASE`, `NULLIF`, `COLLATE` and casts to a string type, when its value there is
    /// certainly unquoted: like plpgsql_check, the caller's value of a parameter, a value from the
    /// database, assigned by `INTO`, `FETCH`, `GET DIAGNOSTICS` or a loop over a query, or a
    /// value built from one of these. The target of `SELECT ... INTO` holds the value that the
    /// `SELECT` gives it, so that of `SELECT quote_ident(name) INTO n FROM t` is safe.
    ///
    /// It follows the last value assigned to a variable before the statement on every path, or
    /// else all the values assigned to it, and reports nothing if any of them may be safe or
    /// isn't known, like the result of a function of the schema. The `USING` values aren't SQL
    /// and are never reported.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create function app.count_rows(tab text) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from ' || tab into n;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create function app.count_rows(tab text) returns bigint language plpgsql as $$
    /// declare n bigint;
    /// begin
    ///   execute 'select count(*) from ' || quote_ident(tab) into n;
    ///   return n;
    /// end
    /// $$;
    /// ```
    ///
    pub NoUnsafeDynamicSql {
        version: "next",
        name: "noUnsafeDynamicSql",
        severity: Severity::Warning,
        recommended: false,
        sources: &[RuleSource::PlpgsqlCheck("sql-injection")],
    }
}

impl LinterRule for NoUnsafeDynamicSql {
    type Options = ();

    const SCOPE: RuleScope = RuleScope::PlpgsqlFunction;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let Some(plpgsql) = ctx.plpgsql() else {
            return Vec::new();
        };
        // Only the parameters of a function have a value from outside: a `DO` block runs what
        // its author wrote.
        let NodeEnum::CreateFunctionStmt(create_fn) = ctx.stmt() else {
            return Vec::new();
        };
        let function = plpgsql.function();
        let values = Values::new(ctx, plpgsql, create_fn);

        let mut diagnostics = Vec::new();
        for (index, stmt) in function.statements().enumerate() {
            let Some(query) = stmt.dynamic_query() else {
                continue;
            };
            let Some(value) = query.value() else {
                continue;
            };
            let Some((_, context)) = plpgsql
                .expressions()
                .iter()
                .find(|(expr, _)| std::ptr::eq(*expr, query))
            else {
                continue;
            };
            let location = plpgsql.locations().statements.get(index);
            let statement_range = location.and_then(|location| location.range);
            let embedded = location.and_then(|location| {
                let expression = location
                    .expressions
                    .iter()
                    .find(|expression| std::ptr::eq(expression.expr, query))?;
                Some(expression.statement.clone()?.into_select(value))
            });
            let sql = embedded.as_ref().map_or_else(
                || format!("SELECT {value}"),
                |embedded| embedded.sql.clone(),
            );
            let Some(operands) = values.operands(&sql, 0, context) else {
                continue;
            };
            for operand in operands.references {
                let Taint::Unsafe(source) = values.value_at(operand.dno, Some(index)) else {
                    continue;
                };
                let name = values.name(operand.dno);
                let span = embedded
                    .as_ref()
                    .zip(operand.span)
                    .map(|(embedded, span)| embedded.source_range(span))
                    .or(statement_range)
                    .or(Some(plpgsql.body_range()));
                let kind = if operand.dno < create_fn.parameters.len() {
                    "Parameter"
                } else {
                    "Variable"
                };
                let mut diagnostic = match source {
                    Source::Parameter(parameter) if parameter == operand.dno => LinterDiagnostic::new(
                        rule_category!(),
                        span,
                        markup! {
                            "Parameter "<Emphasis>{name}</Emphasis>" is concatenated into dynamic SQL without quoting."
                        },
                    ),
                    Source::Parameter(parameter) => {
                        let parameter = values.name(parameter);
                        LinterDiagnostic::new(
                            rule_category!(),
                            span,
                            markup! {
                                {kind}" "<Emphasis>{name}</Emphasis>" holds parameter "<Emphasis>{parameter}</Emphasis>" without quoting, and is concatenated into dynamic SQL."
                            },
                        )
                    }
                    Source::Query(assignment) => LinterDiagnostic::new(
                        rule_category!(),
                        span,
                        markup! {
                            {kind}" "<Emphasis>{name}</Emphasis>" holds a value from the database without quoting, and is concatenated into dynamic SQL."
                        },
                    )
                    .detail(
                        plpgsql.statement_range(assignment),
                        "This statement assigns it a value that the database returns, which can be SQL.",
                    ),
                };
                let runs = match source {
                    Source::Parameter(_) => {
                        "This statement runs the string as SQL, so a caller can pass SQL in the parameter."
                    }
                    Source::Query(_) => "This statement runs the string as SQL.",
                };
                diagnostic = diagnostic
                    .detail(statement_range, runs)
                    .note(markup! {
                        "Quote it with "<Emphasis>"quote_ident"</Emphasis>" for a name or "<Emphasis>"quote_literal"</Emphasis>" for a value, or pass a value with "<Emphasis>"USING"</Emphasis>"."
                    });
                diagnostics.push(diagnostic);
            }
        }
        diagnostics
    }
}

/// How many values of variables [`Values::value_at`] follows at most for one operand of a query
/// of dynamic SQL, through the variables in the values assigned to them. More are unknown.
const VALUES_MAX: usize = 64;

/// Where an unquoted string comes from, see [`Taint::Unsafe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// The value that the caller passes to the parameter with this `dno`.
    Parameter(usize),
    /// A value that the database returns to the statement with this index into
    /// [`PLpgSqlFunction::statements`]: of `INTO`, `FETCH`, `GET DIAGNOSTICS` or a loop over a
    /// query.
    ///
    /// [`PLpgSqlFunction::statements`]: pgls_query::protobuf::PLpgSqlFunction::statements
    Query(usize),
}

/// Whether a string can be SQL that the caller or the data chose, like plpgsql_check tells
/// ([`plpgsql_check_is_sql_injection_vulnerable`]).
///
/// [`plpgsql_check_is_sql_injection_vulnerable`]: https://github.com/okbob/plpgsql_check/blob/24511180cb5c23c640eabc9be99f282213dc055c/src/expr_walk.c#L1211
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taint {
    /// Certainly has an unquoted string from `Source` in it, if it isn't `NULL`.
    Unsafe(Source),
    /// Certainly `NULL`, which `EXECUTE` rejects.
    Null,
    /// Safe, or not certain.
    Other,
}

/// The expressions whose strings an expression has in it as they are, see
/// [`Node::string_operands`](pgls_query::protobuf::Node::string_operands).
struct Operands {
    /// Those that are variables or parameters.
    references: Vec<Operand>,
    /// Whether all others are `NULL`.
    others_null: bool,
    /// Whether a column, a name that isn't a variable or a parameter, is one.
    columns: bool,
}

/// A variable or parameter in the string of an expression, see [`Operands`].
struct Operand {
    /// Its datum.
    dno: usize,
    /// Where it is in the SQL of the expression.
    span: Option<TextRange>,
}

/// The strings that the variables of a PL/pgSQL function hold, as far as they are certain.
///
/// A variable holds the value of the statement that assigns it last on every path to the
/// statement that reads it, see [`PlpgsqlFlow::last_assignment`], or else any of the values
/// assigned to it. Like plpgsql_check ([`plpgsql_check_target`], [`check_stmt`]), the targets
/// of `INTO`, `FETCH` and `GET DIAGNOSTICS` and the variables of a loop over a query hold a
/// value from the database, which isn't safe, and an assignment the value of its expression.
/// Unlike plpgsql_check, a target of `SELECT ... INTO` holds the value of the expression that
/// the `SELECT` gives it, which is from the database where it has a column in its string, like
/// `name` of `SELECT name INTO n FROM t`, but not of `string_agg(format('%I', name), ',')`.
/// A parameter starts with the caller's value, an `OUT` parameter with `NULL`, and a variable
/// with its default. A variable that a `CALL` may assign, that of a `FOREACH` loop, and a value
/// that a function of the schema returns aren't certain. Only strings can be SQL: variables of
/// a type of the string category, `S`, also a domain over one or `citext`.
///
/// [`PlpgsqlFlow::last_assignment`]: pgls_query_ext::plpgsql_flow::PlpgsqlFlow::last_assignment
/// [`plpgsql_check_target`]: https://github.com/okbob/plpgsql_check/blob/24511180cb5c23c640eabc9be99f282213dc055c/src/stmtwalk.c#L75
/// [`check_stmt`]: https://github.com/okbob/plpgsql_check/blob/24511180cb5c23c640eabc9be99f282213dc055c/src/stmtwalk.c#L1270
struct Values<'c, 'a> {
    ctx: &'c LinterRuleContext<'a, NoUnsafeDynamicSql>,
    plpgsql: &'c PlpgsqlFunctionContext<'a>,
    create_fn: &'c CreateFunctionStmt,
    statements: Vec<&'a PLpgSqlStmt>,
    /// The statements that may assign each datum, by `dno`, sorted.
    assignments: Vec<Vec<usize>>,
    /// The block that declares each datum, by `dno`. `None` for the parameters and the
    /// variables of the function's block.
    blocks: Vec<Option<usize>>,
    /// The values of variables that [`Self::value_at`] follows, against loops.
    following: RefCell<Vec<(usize, Option<usize>)>>,
    /// How many values [`Self::value_at`] followed for the current operand.
    followed: Cell<usize>,
    /// Whether a loop or [`VALUES_MAX`] cut the values that [`Self::value_at`] follows short
    /// since this was last reset, so that what they give isn't the value everywhere.
    cut: Cell<bool>,
    /// The string that each statement of an assignment assigns, by its index, once known.
    assigned: Vec<Cell<Option<Taint>>>,
    /// The string that each datum starts with, by `dno`, once known.
    initial: Vec<Cell<Option<Taint>>>,
}

impl<'c, 'a> Values<'c, 'a> {
    fn new(
        ctx: &'c LinterRuleContext<'a, NoUnsafeDynamicSql>,
        plpgsql: &'c PlpgsqlFunctionContext<'a>,
        create_fn: &'c CreateFunctionStmt,
    ) -> Self {
        let function = plpgsql.function();
        let statements: Vec<&'a PLpgSqlStmt> = function.statements().collect();
        let mut assignments = vec![Vec::new(); function.datums.len()];
        let mut blocks = vec![None; function.datums.len()];
        for (index, stmt) in statements.iter().enumerate() {
            for target in stmt.targets() {
                let members = function
                    .datums
                    .get(target)
                    .map(|datum| datum.members())
                    .unwrap_or_default();
                for dno in std::iter::once(target).chain(members) {
                    if let Some(assignments) = assignments.get_mut(dno)
                        && assignments.last() != Some(&index)
                    {
                        assignments.push(index);
                    }
                }
            }
            if let Some(Stmt::StmtBlock(block)) = &stmt.node {
                for &dno in &block.initvarnos {
                    if let Some(declared) = usize::try_from(dno)
                        .ok()
                        .and_then(|dno| blocks.get_mut(dno))
                    {
                        *declared = Some(index);
                    }
                }
            }
        }
        Self {
            ctx,
            plpgsql,
            create_fn,
            assignments,
            blocks,
            following: RefCell::new(Vec::new()),
            followed: Cell::new(0),
            cut: Cell::new(false),
            assigned: statements.iter().map(|_| Cell::new(None)).collect(),
            initial: function.datums.iter().map(|_| Cell::new(None)).collect(),
            statements,
        }
    }

    /// The name of the parameter or variable `dno`, `$n` for a parameter without one.
    fn name(&self, dno: usize) -> String {
        if dno < self.create_fn.parameters.len() {
            return match self
                .create_fn
                .parameters
                .get(dno)
                .and_then(|parameter| parameter.node.as_ref())
            {
                Some(NodeEnum::FunctionParameter(parameter)) if !parameter.name.is_empty() => {
                    parameter.name.clone()
                }
                _ => format!("${}", dno + 1),
            };
        }
        self.plpgsql
            .function()
            .datums
            .get(dno)
            .and_then(|datum| datum.name())
            .unwrap_or_default()
            .to_owned()
    }

    /// The operands of the string of the value of the column `column` of `sql`, a `SELECT`,
    /// whose names are those in scope in `context`: the parameters and variables of
    /// [`Node::string_operands`] and of the casts to a string type among them. `None` if it
    /// doesn't parse, or is a set operation.
    ///
    /// Cost: a parse and a resolution of `sql`.
    ///
    /// [`Node::string_operands`]: pgls_query::protobuf::Node::string_operands
    fn operands(&self, sql: &str, column: usize, context: &FunctionContext) -> Option<Operands> {
        let mut branches = self.branch_operands(sql, column, context)?;
        let operands = branches.pop()?;
        branches.is_empty().then_some(operands)
    }

    /// The [`Self::operands`] of each query of `sql` that its rows can come from, like the two of
    /// `SELECT a UNION SELECT b`, the rows of a `VALUES`, and the left one of an `EXCEPT`. `None`
    /// also if one has no such column.
    ///
    /// Cost: a parse and a resolution of `sql`.
    fn branch_operands(
        &self,
        sql: &str,
        column: usize,
        context: &FunctionContext,
    ) -> Option<Vec<Operands>> {
        let root = pgls_query::parse(sql).ok()?.into_root()?;
        let NodeEnum::SelectStmt(select) = &root else {
            return None;
        };
        let mut values = Vec::new();
        let mut selects = vec![&**select];
        while let Some(select) = selects.pop() {
            if select.op() != SetOperation::SetopNone {
                selects.extend(select.larg.as_deref());
                if select.op() != SetOperation::SetopExcept {
                    selects.extend(select.rarg.as_deref());
                }
                continue;
            }
            if !select.values_lists.is_empty() {
                for row in &select.values_lists {
                    let Some(NodeEnum::List(row)) = &row.node else {
                        return None;
                    };
                    values.push(row.items.get(column)?);
                }
                continue;
            }
            let Some(NodeEnum::ResTarget(target)) = select
                .target_list
                .get(column)
                .and_then(|target| target.node.as_ref())
            else {
                return None;
            };
            values.push(target.val.as_deref()?);
        }
        let resolution = pgls_resolve::resolve(ResolveParams {
            stmt: &root,
            catalog: self.ctx.catalog(),
            search_path: self.ctx.session().search_path(),
            function: Some(context),
            transition_tables: self.plpgsql.transition_tables(self.ctx.file_context()),
            sql: Some(sql),
            collect_references: true,
            collect_lookups: false,
        });
        let names = self.plpgsql.names();
        let reference = |location: i32| {
            resolution
                .references
                .iter()
                .find_map(|reference| match reference {
                    Reference::Parameter {
                        location: at,
                        span,
                        index,
                    } if *at == location => Some(Operand {
                        dno: *index,
                        span: *span,
                    }),
                    Reference::Variable {
                        location: at,
                        span,
                        index,
                    } if *at == location => Some(Operand {
                        dno: names?.variables.get(*index)?.dno,
                        span: *span,
                    }),
                    _ => None,
                })
        };
        // A cast to a type of the string category keeps the string ([`TypeCategory`]).
        //
        // [`TypeCategory`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_coerce.c#L2979
        let is_string_type = |location: i32| {
            resolution.references.iter().any(|reference| {
                matches!(
                    reference,
                    Reference::Type { location: at, type_info, .. }
                        if *at == location && type_info.category == Some('S')
                )
            })
        };
        let operands_of = |value: &Node| {
            let mut operands = Operands {
                references: Vec::new(),
                others_null: true,
                columns: false,
            };
            let mut stack = value.string_operands();
            stack.reverse();
            while let Some(operand) = stack.pop() {
                match operand.node.as_ref() {
                    Some(NodeEnum::ColumnRef(column)) => match reference(column.location) {
                        Some(operand) => operands.references.push(operand),
                        None => {
                            operands.others_null = false;
                            operands.columns = true;
                        }
                    },
                    Some(NodeEnum::ParamRef(parameter)) => match reference(parameter.location) {
                        Some(operand) => operands.references.push(operand),
                        None => operands.others_null = false,
                    },
                    Some(NodeEnum::TypeCast(cast))
                        if cast.type_name.as_ref().is_some_and(|type_name| {
                            type_name.array_bounds.is_empty() && is_string_type(type_name.location)
                        }) =>
                    {
                        let Some(argument) = cast.arg.as_deref() else {
                            continue;
                        };
                        stack.extend(argument.string_operands().into_iter().rev());
                    }
                    Some(NodeEnum::AConst(constant)) if constant.isnull => {}
                    _ => operands.others_null = false,
                }
            }
            operands
        };
        Some(values.into_iter().map(operands_of).collect())
    }

    /// The string that the parameter or variable `dno` holds when the statement `at` starts,
    /// or at the start of the function if `None`.
    ///
    /// Cost: [`PlpgsqlFlow::last_assignment`], and [`Self::operands`] of the values assigned to
    /// it, for at most [`VALUES_MAX`] variables.
    ///
    /// [`PlpgsqlFlow::last_assignment`]: pgls_query_ext::plpgsql_flow::PlpgsqlFlow::last_assignment
    fn value_at(&self, dno: usize, at: Option<usize>) -> Taint {
        if !self.is_string(dno) || self.plpgsql.usage().may_be_call_argument(dno) {
            return Taint::Other;
        }
        let depth = self.following.borrow().len();
        if depth == 0 {
            self.followed.set(0);
        }
        if self.followed.get() >= VALUES_MAX {
            self.cut.set(true);
            return Taint::Other;
        }
        self.followed.set(self.followed.get() + 1);
        // A value assigned in a loop from the value of the variable before: the other values
        // assigned to it tell.
        if self.following.borrow().contains(&(dno, at)) {
            self.cut.set(true);
            return Taint::Null;
        }
        self.following.borrow_mut().push((dno, at));
        let taint = self.value_before(dno, at);
        self.following.borrow_mut().pop();
        taint
    }

    /// See [`Self::value_at`].
    fn value_before(&self, dno: usize, at: Option<usize>) -> Taint {
        let Some(at) = at else {
            return self.initial(dno);
        };
        let assignments = self
            .assignments
            .get(dno)
            .map(Vec::as_slice)
            .unwrap_or_default();
        match self
            .plpgsql
            .flow()
            .last_assignment(&self.statements, dno, assignments, at)
        {
            LastAssignment::Statement(assignment) => self.assigned(dno, assignment),
            LastAssignment::Initial => self.initial(dno),
            LastAssignment::Unknown => {
                // Any of its values, if they are all unsafe or `NULL`. The source is that of the
                // last assignment before the statement, the one most likely to reach it.
                let mut unsafe_source = None;
                let values = std::iter::once((None, self.initial(dno))).chain(
                    assignments
                        .iter()
                        .map(|&assignment| (Some(assignment), self.assigned(dno, assignment))),
                );
                for (assignment, taint) in values {
                    match taint {
                        Taint::Unsafe(source) => {
                            if unsafe_source.is_none() || assignment.is_some_and(|a| a < at) {
                                unsafe_source = Some(source);
                            }
                        }
                        Taint::Null => {}
                        Taint::Other => return Taint::Other,
                    }
                }
                unsafe_source.map_or(Taint::Null, Taint::Unsafe)
            }
        }
    }

    /// The string that the statement `index` assigns to the variable `dno`.
    fn assigned(&self, dno: usize, index: usize) -> Taint {
        // An assignment has one target, so its string is the same wherever it is read.
        match self
            .statements
            .get(index)
            .and_then(|stmt| stmt.node.as_ref())
        {
            Some(Stmt::StmtAssign(_)) => match self.assigned.get(index) {
                Some(known) => self.once(known, || self.assigned_now(dno, index)),
                None => Taint::Other,
            },
            _ => self.assigned_now(dno, index),
        }
    }

    /// See [`Self::assigned`].
    fn assigned_now(&self, dno: usize, index: usize) -> Taint {
        match self
            .statements
            .get(index)
            .and_then(|stmt| stmt.node.as_ref())
        {
            Some(Stmt::StmtAssign(assign)) if usize::try_from(assign.varno).ok() == Some(dno) => {
                let Some(expr) = &assign.expr else {
                    return Taint::Other;
                };
                // Not an element of an array, nor a field of a record. A string variable has
                // neither, so its target has at most a qualifier: `block.name`, or `"a.b"`.
                let is_variable = matches!(
                    self.plpgsql
                        .function()
                        .datums
                        .get(dno)
                        .and_then(|datum| datum.node.as_ref()),
                    Some(p_lpg_sql_datum::Node::Var(_))
                );
                if expr
                    .assignment()
                    .is_none_or(|(target, _)| !is_variable && target.contains(['[', '.']))
                {
                    return Taint::Other;
                }
                self.expression(expr, |operand| self.value_at(operand, Some(index)))
            }
            Some(Stmt::StmtExecsql(execsql)) => self
                .selected(dno, index, execsql)
                .unwrap_or(Taint::Unsafe(Source::Query(index))),
            Some(
                Stmt::StmtDynexecute(_)
                | Stmt::StmtFetch(_)
                | Stmt::StmtGetdiag(_)
                | Stmt::StmtFors(_)
                | Stmt::StmtForc(_)
                | Stmt::StmtDynfors(_),
            ) => Taint::Unsafe(Source::Query(index)),
            _ => Taint::Other,
        }
    }

    /// The string that `execsql`, the statement `index`, assigns to `dno` with `INTO`, if its
    /// query is a `SELECT`: that of the column it assigns to `dno`, which comes from the database
    /// if a column is in its string ([`exec_move_row`]). The row of a `UNION` can come from any
    /// of its queries, so it is only unsafe if none of them may be safe. `None` for other
    /// queries, and if it isn't known which column it is.
    ///
    /// [`exec_move_row`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L6961
    fn selected(&self, dno: usize, index: usize, execsql: &PLpgSqlStmtExecsql) -> Option<Taint> {
        let expr = execsql.sqlstmt.as_ref()?;
        let target = usize::try_from(execsql.target_dno).ok()?;
        let column = if target == dno {
            0
        } else {
            self.plpgsql
                .function()
                .datums
                .get(target)?
                .members()
                .iter()
                .position(|&member| member == dno)?
        };
        let mut result = Taint::Null;
        for operands in self.branch_operands(&expr.query, column, self.plpgsql.scope(expr)?)? {
            let taint = self.taint(&operands, |operand| self.value_at(operand, Some(index)));
            match taint {
                Taint::Unsafe(_) => result = taint,
                _ if operands.columns => result = Taint::Unsafe(Source::Query(index)),
                Taint::Other => return Some(Taint::Other),
                Taint::Null => {}
            }
        }
        Some(result)
    }

    /// The string that the parameter or variable `dno` starts with: the caller's value of a
    /// parameter, `NULL` for an `OUT` parameter, and the default of a variable, which its block
    /// assigns when it starts, after those of the variables declared before it
    /// ([`exec_stmt_block`]).
    ///
    /// [`exec_stmt_block`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1663
    fn initial(&self, dno: usize) -> Taint {
        match self.initial.get(dno) {
            Some(known) => self.once(known, || self.initial_now(dno)),
            None => Taint::Other,
        }
    }

    /// `known`, or else what `taint` gives, which is kept in `known` unless a loop or
    /// [`VALUES_MAX`] cut the values it followed short, see [`Self::cut`]. Each assignment and
    /// default is then read once, so that following a variable reads each value it was built
    /// from once, not once per statement that reads it.
    fn once(&self, known: &Cell<Option<Taint>>, taint: impl FnOnce() -> Taint) -> Taint {
        if let Some(taint) = known.get() {
            return taint;
        }
        let cut = self.cut.replace(false);
        let taint = taint();
        if !self.cut.get() {
            known.set(Some(taint));
        }
        self.cut.set(cut || self.cut.get());
        taint
    }

    /// See [`Self::initial`].
    fn initial_now(&self, dno: usize) -> Taint {
        if let Some(parameter) = self.create_fn.parameters.get(dno) {
            let Some(NodeEnum::FunctionParameter(parameter)) = &parameter.node else {
                return Taint::Other;
            };
            return match parameter.mode() {
                FunctionParameterMode::FuncParamOut | FunctionParameterMode::FuncParamTable => {
                    Taint::Null
                }
                _ => Taint::Unsafe(Source::Parameter(dno)),
            };
        }
        let Some(default) = self
            .plpgsql
            .function()
            .datums
            .get(dno)
            .and_then(|datum| datum.default_value())
        else {
            return Taint::Null;
        };
        let block = self.blocks.get(dno).copied().flatten();
        self.expression(default, |operand| {
            if operand < self.create_fn.parameters.len()
                || self.blocks.get(operand).copied().flatten() != block
            {
                self.value_at(operand, block)
            } else if operand < dno {
                self.initial(operand)
            } else {
                Taint::Null
            }
        })
    }

    /// The string of the value of `expr`, an expression of the function, from the strings of
    /// the parameters and variables in it, `operand`.
    fn expression(&self, expr: &PLpgSqlExpr, operand: impl Fn(usize) -> Taint) -> Taint {
        let (Some(value), Some(context)) = (expr.value(), self.plpgsql.scope(expr)) else {
            return Taint::Other;
        };
        let Some(operands) = self.operands(&format!("SELECT {value}"), 0, context) else {
            return Taint::Other;
        };
        self.taint(&operands, operand)
    }

    /// The string of an expression with `operands`, from the strings of the parameters and
    /// variables among them, `operand`.
    fn taint(&self, operands: &Operands, operand: impl Fn(usize) -> Taint) -> Taint {
        let mut null = operands.others_null;
        for reference in &operands.references {
            match operand(reference.dno) {
                Taint::Unsafe(source) => return Taint::Unsafe(source),
                Taint::Null => {}
                Taint::Other => null = false,
            }
        }
        if null { Taint::Null } else { Taint::Other }
    }

    /// Whether the parameter or variable `dno` holds a string: its type is in the string
    /// category, `S`, like `text`, `varchar`, a domain over one, or `citext`
    /// ([`get_type_category_preferred`]).
    ///
    /// [`get_type_category_preferred`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/cache/lsyscache.c#L3012
    fn is_string(&self, dno: usize) -> bool {
        let function = self.plpgsql.function();
        if let Some(Some(p_lpg_sql_datum::Node::Var(var))) =
            function.datums.get(dno).map(|datum| datum.node.as_ref())
            && var
                .datatype
                .as_ref()
                .is_some_and(|datatype| datatype.is_string())
        {
            return true;
        }
        let Some(Some(Type::Named(id))) =
            self.plpgsql.datum_types(self.ctx.file_context()).get(dno)
        else {
            return false;
        };
        self.ctx
            .catalog()
            .type_by_id(id)
            .found()
            .is_some_and(|info| info.category == Some('S'))
    }
}

#[cfg(test)]
mod tests {
    fn spans(sql: &str) -> Vec<String> {
        crate::spanned_texts("security", "noUnsafeDynamicSql", sql)
    }

    #[test]
    fn points_at_the_parameter() {
        assert_eq!(
            spans(
                "create function f(tab text, n int) returns void language plpgsql as $$
                begin
                  execute 'delete from ' || tab || ' where id = ' || n;
                  execute 'delete from ' || $1;
                end $$"
            ),
            ["tab", "$1"]
        );
    }

    /// A variable is reported where the query names it, not where it is assigned.
    #[test]
    fn points_at_the_variable() {
        assert_eq!(
            spans(
                "create function f(tab text) returns void language plpgsql as $$
                declare q text := 'delete from ' || upper(tab); n text;
                begin
                  execute q;
                  select name into n from t;
                  execute 'drop table ' || coalesce(n, 't') || ';';
                end $$"
            ),
            ["q", "n"]
        );
    }

    /// A parameter of a string type of an extension, like `citext`, is a string too.
    #[test]
    fn extension_string_types() {
        let snapshot = pgls_catalog::Snapshot {
            types: vec![pgls_catalog::PostgresType {
                id: 9100,
                schema: "public".into(),
                name: "citext".into(),
                typtype: "b".into(),
                typcategory: "S".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let catalog = pgls_catalog::CatalogBase::new(std::sync::Arc::new(snapshot));
        assert_eq!(
            crate::spanned_texts_with_catalog(
                "security",
                "noUnsafeDynamicSql",
                "create function f(tab citext) returns void language plpgsql as $$
                begin
                  execute 'delete from ' || tab;
                end $$",
                std::sync::Arc::new(catalog),
            ),
            ["tab"]
        );
    }

    /// The spans are in the source, also where the body escapes quotes.
    #[test]
    fn points_into_an_escaped_body() {
        assert_eq!(
            spans(
                "select 1; create function f(tab text) returns void language plpgsql as 'begin execute ''truncate '' || tab; end'"
            ),
            ["tab"]
        );
    }
}

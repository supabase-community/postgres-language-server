//! The state of name resolution: the catalog, the names in scope, and the findings so far.

use pgls_catalog::Catalog;
use std::{cell::OnceCell, mem::Discriminant};

use pgls_text_size::{TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use pgls_query::{
    NodeEnum,
    protobuf::{self, CoercionForm, FuncCall},
};

use super::{
    Finding, FindingKind, FunctionContext, PlpgsqlScope, Reference, Resolution,
    ResolvedCallArgument, TransitionTable, VariableConflict,
    column_name::target_name_with,
    lookups::{LookupKind, SearchPathLookup},
    output::QueryOutput,
    plpgsql::PlpgsqlName,
    scope::{Cte, Level, OutputNames},
    span::Tokens,
};
use pgls_catalog::TypeKind;
use pgls_catalog::typing::{Decision, ResolvedFunction, Type, TypeId, type_is_rowtype};
use pgls_catalog::{Lookup, OperatorInfo, TypeInfo};

pub(super) struct Resolver<'a> {
    pub catalog: &'a Catalog,
    pub search_path: &'a [String],
    pub function: Option<&'a FunctionContext>,
    sql: Option<&'a str>,
    /// The tokens of `sql`, scanned when the first span is needed.
    tokens: OnceCell<Option<Tokens<'a>>>,
    findings: Vec<Finding>,
    /// The FROM items of the enclosing query levels, innermost last. See
    /// [`Resolver::in_level`].
    levels: Vec<Level>,
    /// The common table expressions in scope, innermost last. See [`Resolver::with_ctes`].
    ctes: Vec<Cte>,
    /// The references resolved so far, when they are being collected.
    references: Option<Vec<Reference>>,
    /// The location and kind of each reference in `references`.
    recorded: FxHashSet<(i32, Discriminant<Reference>)>,
    /// The names looked up through the search path so far, when they are being collected.
    lookups: Option<Vec<SearchPathLookup>>,
    /// The location and kind of each lookup in `lookups`.
    recorded_lookups: FxHashSet<(i32, LookupKind)>,
    /// What the clause being resolved allows. See [`Resolver::with_context`].
    context: Context,
    /// How many queries and data-modifying statements the resolver is in. See
    /// [`Resolver::in_query`].
    query_depth: usize,
    /// The output columns of the subqueries of sublinks resolved so far, by the address of the
    /// subquery's node, so that typing a sublink doesn't resolve its subquery again. Resolving
    /// it again at every level of nested subqueries took time exponential in their depth.
    subquery_outputs: FxHashMap<usize, Option<QueryOutput>>,
    /// Whether a name that is both a PL/pgSQL variable and a column is reported. See
    /// [`Resolver::reporting_variable_conflicts`].
    variable_conflicts: bool,
    /// See [`Resolver::with_transition_tables`].
    transition_tables: Option<&'a [TransitionTable]>,
}

/// What a name in a function body that may not be a column means: a parameter, a variable of a
/// PL/pgSQL function, or a name that an `ALIAS FOR` declaration may give to either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FunctionName {
    /// The parameter at this index of [`FunctionContext::params`].
    Param(usize),
    /// The variable at this index of [`crate::PlpgsqlNames::variables`].
    Variable(usize),
    Alias,
}

/// What the clause being resolved allows, including in its subqueries.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Context {
    /// Set while resolving a clause whose unqualified names can only be columns of one relation,
    /// like the index predicate of `ON CONFLICT`, so they are not recorded as column lookups.
    pub single_relation: bool,
    /// Set while resolving the RETURNING list of MERGE, including its subqueries, where
    /// `merge_action()` is allowed.
    pub merge_returning: bool,
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(
        catalog: &'a Catalog,
        search_path: &'a [String],
        function: Option<&'a FunctionContext>,
        sql: Option<&'a str>,
    ) -> Self {
        Self {
            catalog,
            search_path,
            function,
            sql,
            tokens: OnceCell::new(),
            findings: Vec::new(),
            levels: Vec::new(),
            ctes: Vec::new(),
            references: None,
            recorded: FxHashSet::default(),
            lookups: None,
            recorded_lookups: FxHashSet::default(),
            context: Context::default(),
            query_depth: 0,
            subquery_outputs: FxHashMap::default(),
            variable_conflicts: false,
            transition_tables: None,
        }
    }

    /// Sets the transition tables of the triggers that run the PL/pgSQL trigger function being
    /// resolved, if they are known, see [`Self::may_be_transition_table`].
    pub(crate) fn with_transition_tables(mut self, tables: Option<&'a [TransitionTable]>) -> Self {
        self.transition_tables = tables;
        self
    }

    /// Reports names that are both a PL/pgSQL variable and a column under
    /// `#variable_conflict error`. Postgres only resolves variables in the statements it parses
    /// with PL/pgSQL's hooks, not in utility statements such as `CREATE VIEW`, which it parses
    /// when it runs them.
    pub(crate) fn reporting_variable_conflicts(mut self, report: bool) -> Self {
        self.variable_conflicts = report;
        self
    }

    /// Collects the references and the search path lookups of the statement too.
    pub(crate) fn collecting(mut self, references: bool, lookups: bool) -> Self {
        self.references = references.then(Vec::new);
        self.lookups = lookups.then(Vec::new);
        self
    }

    /// The resolution of a statement: what the resolver found, with the output columns of its
    /// query.
    pub(crate) fn into_resolution(self, output: Option<QueryOutput>) -> Resolution {
        let mut lookups = self.lookups.unwrap_or_default();
        lookups.sort_by_key(|lookup| lookup.location);

        Resolution {
            // `Resolver::report_with_span` keeps each finding once.
            findings: self.findings,
            references: self.references.unwrap_or_default(),
            lookups,
            output,
        }
    }

    /// Whether the resolver found anything Postgres would reject.
    pub(crate) fn has_findings(&self) -> bool {
        !self.findings.is_empty()
    }

    /// Runs `f`, and drops the findings it reports.
    pub(crate) fn without_findings<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let findings = self.findings.len();
        let result = f(self);
        self.findings.truncate(findings);
        result
    }

    /// Remembers the output columns of `query`, the subquery of a sublink.
    pub(crate) fn remember_subquery_output(
        &mut self,
        query: &protobuf::Node,
        output: Option<QueryOutput>,
    ) {
        self.subquery_outputs
            .insert(std::ptr::from_ref(query) as usize, output);
    }

    /// The output columns of `query`, the subquery of a sublink, if it was resolved before.
    pub(crate) fn subquery_output(&self, query: &protobuf::Node) -> Option<&Option<QueryOutput>> {
        self.subquery_outputs
            .get(&(std::ptr::from_ref(query) as usize))
    }

    /// The FROM items of the enclosing query levels, innermost last.
    pub(crate) fn levels(&self) -> &[Level] {
        &self.levels
    }

    /// Runs `f` with the FROM items of `level` visible, innermost, and returns its result and
    /// the level, with what `f` changed in it.
    pub(crate) fn in_level<T>(
        &mut self,
        level: Level,
        f: impl FnOnce(&mut Self) -> T,
    ) -> (T, Level) {
        let depth = self.levels.len();
        self.levels.push(level);
        let result = f(self);
        // Only this method pushes and pops levels, so `f` leaves them as it found them.
        debug_assert_eq!(self.levels.len(), depth + 1, "unbalanced query levels");
        let level = self.levels.pop().unwrap_or_default();
        (result, level)
    }

    /// The common table expressions in scope, innermost last.
    pub(crate) fn ctes(&self) -> &[Cte] {
        &self.ctes
    }

    /// Runs `f`, and forgets the common table expressions it defines when it returns, like the
    /// end of the statement whose `WITH` defines them.
    pub(crate) fn with_ctes<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let ctes = self.ctes.len();
        let result = f(self);
        self.ctes.truncate(ctes);
        result
    }

    /// Makes `cte` visible, innermost.
    pub(crate) fn define_cte(&mut self, cte: Cte) {
        self.ctes.push(cte);
    }

    /// The innermost visible common table expression with this name.
    pub(crate) fn cte_mut(&mut self, name: &str) -> Option<&mut Cte> {
        self.ctes.iter_mut().rev().find(|cte| cte.name == name)
    }

    /// Runs `f` inside a query or data-modifying statement.
    pub(crate) fn in_query<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.query_depth += 1;
        let result = f(self);
        self.query_depth -= 1;
        result
    }

    /// Whether the resolver is inside a query or data-modifying statement.
    pub(crate) fn in_any_query(&self) -> bool {
        self.query_depth > 0
    }

    /// What the clause being resolved allows.
    pub(crate) fn context(&self) -> Context {
        self.context
    }

    /// Runs `f` with `context`, and restores the one before when it returns.
    pub(crate) fn with_context<T>(
        &mut self,
        context: Context,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let outer = std::mem::replace(&mut self.context, context);
        let result = f(self);
        self.context = outer;
        result
    }

    /// Names the output columns of the innermost level's select list, which `ORDER BY` and
    /// `GROUP BY` can reference by bare name.
    pub(crate) fn set_output_names(&mut self, names: Vec<String>) {
        if let Some(level) = self.levels.last_mut() {
            level.output_names = names;
        }
    }

    /// Whether bare column names can refer to the output columns of the innermost level, as in
    /// `ORDER BY` and `GROUP BY`.
    pub(crate) fn set_output_names_visible(&mut self, visible: OutputNames) {
        if let Some(level) = self.levels.last_mut() {
            level.output_names_visible = visible;
        }
    }

    /// The index of the parameter of the SQL function with this name.
    pub(crate) fn function_param_index(&self, name: &str) -> Option<usize> {
        self.function?.param_index(name)
    }

    /// The names in scope in the expression of a PL/pgSQL function being resolved.
    pub(crate) fn plpgsql(&self) -> Option<&'a PlpgsqlScope> {
        self.function?.plpgsql.as_ref()
    }

    /// What `name` means in the function body if it isn't a column: the innermost variable of a
    /// PL/pgSQL function, which shadows parameters, or else a parameter, or else a name that
    /// an `ALIAS FOR` declaration may give to a variable.
    pub(crate) fn function_name(&self, name: &str) -> Option<FunctionName> {
        let variable = self.plpgsql().and_then(|scope| scope.lookup(name));
        match variable {
            Some(PlpgsqlName::Variable(index)) => Some(FunctionName::Variable(index)),
            Some(PlpgsqlName::Param(index)) => Some(FunctionName::Param(index)),
            // An alias may shadow a parameter of the same name.
            Some(PlpgsqlName::Alias) => Some(FunctionName::Alias),
            None => self.function_param_index(name).map(FunctionName::Param),
        }
    }

    /// What a name that is both a variable and a column resolves to. In a SQL function, a column
    /// takes precedence over a parameter ([`sql_fn_post_column_ref`]). In PL/pgSQL, the body's
    /// `#variable_conflict` option decides, or else the database's `plpgsql.variable_conflict`
    /// setting, `error` without a database.
    ///
    /// [`sql_fn_post_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L353
    pub(crate) fn variable_conflict(&self) -> VariableConflict {
        self.plpgsql().map_or(VariableConflict::UseColumn, |scope| {
            scope.names.variable_conflict.unwrap_or_else(|| {
                VariableConflict::of_setting(self.catalog.plpgsql_variable_conflict())
            })
        })
    }

    /// Whether names that are both a variable and a column are reported, see
    /// [`Self::reporting_variable_conflicts`].
    pub(crate) fn reports_variable_conflicts(&self) -> bool {
        self.variable_conflicts && self.variable_conflict() == VariableConflict::Error
    }

    /// Whether PL/pgSQL may read `qualifier.name` as something other than a column: a variable
    /// in the block labelled `qualifier`, a field of the record variable `qualifier`, or a
    /// parameter of the function `qualifier` ([`resolve_column_ref`]).
    ///
    /// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1253
    pub(crate) fn is_plpgsql_qualifier(&self, qualifier: &str) -> bool {
        self.plpgsql().is_some_and(|scope| {
            scope.has_label(qualifier)
                || scope.lookup(qualifier).is_some()
                || self.function_param_index(qualifier).is_some()
                || self
                    .function
                    .is_some_and(|function| function.function_name == qualifier)
        })
    }

    /// Whether PL/pgSQL certainly reads `qualifier.name` as its own: a field of the record
    /// variable `qualifier`, or the variable `name` of the block labelled `qualifier`
    /// ([`resolve_column_ref`]). Not a name that an `ALIAS FOR` may give.
    ///
    /// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083
    pub(crate) fn is_plpgsql_qualified_name(&self, qualifier: &str, name: &str) -> bool {
        matches!(
            self.function_qualified_name(&[qualifier, name]),
            Some((FunctionName::Variable(_), _))
        )
    }

    /// What the qualified name `names`, of two or three names, means in the function body if it
    /// isn't a column, with how many of the names it takes: one for a record or parameter, whose
    /// field is the next name, two for a variable or parameter qualified with the label of its
    /// block or the function's name, as in `label.name` or `label.record.field`. In PL/pgSQL see
    /// [`crate::PlpgsqlScope::lookup_qualified`] ([`resolve_column_ref`]); in a SQL function,
    /// `function.param`, `param.field` and `function.param.field` ([`sql_fn_post_column_ref`]).
    ///
    /// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083
    /// [`sql_fn_post_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/functions.c#L353
    pub(crate) fn function_qualified_name(&self, names: &[&str]) -> Option<(FunctionName, usize)> {
        let function = self.function?;
        if let Some(scope) = self.plpgsql() {
            let (found, used) =
                scope.lookup_qualified(names, &function.params, self.catalog, self.search_path)?;
            let found = match found {
                PlpgsqlName::Variable(index) => FunctionName::Variable(index),
                PlpgsqlName::Param(index) => FunctionName::Param(index),
                PlpgsqlName::Alias => FunctionName::Alias,
            };
            return Some((found, used));
        }
        match names {
            [first, second, ..] if *first == function.function_name => self
                .function_param_index(second)
                .map(|index| (FunctionName::Param(index), 2)),
            [first, _] => self
                .function_param_index(first)
                .map(|index| (FunctionName::Param(index), 1)),
            _ => None,
        }
    }

    /// The composite type of what `name` means, whose fields its fields are, if it is certain:
    /// that of a record variable, see [`crate::PlpgsqlScope::row_type`], or of a parameter, see
    /// [`FunctionParam::row_type`].
    ///
    /// Cost: a type lookup.
    pub(crate) fn function_name_row_type(&self, name: FunctionName) -> Option<TypeInfo> {
        match name {
            FunctionName::Variable(index) => {
                self.plpgsql()?
                    .row_type(index, self.catalog, self.search_path)
            }
            FunctionName::Param(index) => self
                .function?
                .params
                .get(index)?
                .row_type(self.catalog, self.search_path),
            FunctionName::Alias => None,
        }
    }

    /// Whether a relation may be a transition table of a trigger that calls the PL/pgSQL trigger
    /// function being resolved, like `new_table` in `REFERENCING NEW TABLE AS new_table`, which
    /// queries reference by unqualified name ([`scanNameSpaceForENR`]). Without the names of the
    /// transition tables of its triggers, any name may be one, even that of a relation in the
    /// catalog.
    ///
    /// [`scanNameSpaceForENR`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_relation.c#L210
    pub(crate) fn may_be_transition_table(&self, schema: Option<&str>, name: &str) -> bool {
        schema.is_none()
            && self.plpgsql().is_some_and(|scope| scope.names.dml_trigger)
            && self
                .transition_tables
                .is_none_or(|tables| tables.iter().any(|table| table.name == name))
    }

    /// The known transition table that an unqualified relation is, of the triggers that call the
    /// PL/pgSQL trigger function being resolved, see [`Self::may_be_transition_table`].
    pub(crate) fn transition_table(&self, name: &str) -> Option<&'a TransitionTable> {
        if !self.plpgsql().is_some_and(|scope| scope.names.dml_trigger) {
            return None;
        }
        self.transition_tables?
            .iter()
            .find(|table| table.name == name)
    }

    /// The type of what `name` means, if it is certain.
    pub(crate) fn function_name_type(&self, name: FunctionName) -> Option<Type> {
        match name {
            FunctionName::Param(index) => self
                .function?
                .params
                .get(index)?
                .type_in(self.catalog, self.search_path),
            FunctionName::Variable(index) => self
                .plpgsql()?
                .variable(index)?
                .type_in(self.catalog, self.search_path),
            FunctionName::Alias => None,
        }
    }

    /// Whether `name` is a variable or parameter of a PL/pgSQL function of a type that is
    /// certainly not a row, which PL/pgSQL skips as the first of several names: in
    /// `n.x`, `n` names no variable then ([`plpgsql_ns_lookup`]). A variable of a type that
    /// the catalog doesn't know may be a record, see [`crate::PlpgsqlVariable::is_scalar_in`].
    ///
    /// Cost: a type lookup, and one per domain.
    ///
    /// [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
    pub(crate) fn is_scalar_plpgsql_name(&self, name: FunctionName) -> bool {
        let Some(scope) = self.plpgsql() else {
            return false;
        };
        match name {
            FunctionName::Variable(index) => scope
                .variable(index)
                .is_some_and(|variable| variable.is_scalar_in(self.catalog, self.search_path)),
            FunctionName::Param(_) => self
                .function_name_type(name)
                .is_some_and(|ty| type_is_rowtype(self.catalog, &ty) == Decision::Known(false)),
            FunctionName::Alias => false,
        }
    }

    /// Records the parameter or variable that the first `parts` names of the (possibly
    /// qualified) name at `location` reference, like `outer.r` of `outer.r.id`.
    pub(crate) fn record_function_name(&mut self, name: FunctionName, location: i32, parts: usize) {
        match name {
            FunctionName::Param(index) => self.record_parameter(index, location, parts),
            FunctionName::Variable(index) => self.record_variable(index, location, parts),
            FunctionName::Alias => {}
        }
    }

    /// Records a reference to the PL/pgSQL variable at `index` by the first `parts` names of
    /// the name at `location`.
    pub(crate) fn record_variable(&mut self, index: usize, location: i32, parts: usize) {
        if !self.collects_references() {
            return;
        }
        self.record(Reference::Variable {
            location,
            span: self.name_parts_span(location, parts),
            index,
        });
    }

    /// Records a reference to the field `name` of `record`, a parameter or variable whose type
    /// is `row`, by the name at `part`, counted from 0, of the qualified name at `location`, like
    /// `id` of `outer.r.id` for 2. Only if the name is certainly a field: PL/pgSQL reads the name
    /// after a record as its field, whether or not the record has it ([`resolve_column_ref`]),
    /// but skips a scalar. Elsewhere, a field that the row type doesn't have may be a function.
    ///
    /// [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1083
    pub(crate) fn record_field(
        &mut self,
        record: FunctionName,
        row: Option<&TypeInfo>,
        name: &str,
        location: i32,
        part: usize,
    ) {
        if !self.collects_references() {
            return;
        }
        let has_field = row
            .and_then(|row| row.attributes.as_ref())
            .is_some_and(|fields| fields.iter().any(|field| field.name == name));
        if !has_field && (self.plpgsql().is_none() || self.is_scalar_plpgsql_name(record)) {
            return;
        }
        let record = match record {
            FunctionName::Param(index) => index,
            FunctionName::Variable(index) => {
                match self.plpgsql().and_then(|scope| scope.variable(index)) {
                    Some(variable) => variable.dno,
                    None => return,
                }
            }
            FunctionName::Alias => return,
        };
        let span = usize::try_from(location)
            .ok()
            .and_then(|start| self.tokens()?.name_part(start, part))
            .and_then(|(start, end)| {
                Some(TextRange::new(
                    TextSize::try_from(start).ok()?,
                    TextSize::try_from(end).ok()?,
                ))
            });
        let location = span
            .and_then(|span| i32::try_from(u32::from(span.start())).ok())
            .unwrap_or(location);
        self.record(Reference::Field {
            location,
            span,
            record,
            name: name.to_owned(),
        });
    }

    /// Records a reference to the label that the qualified name `names` at `location` takes its
    /// first name as, like `outer` of `outer.total`, see
    /// [`crate::PlpgsqlScope::qualifying_label`].
    pub(crate) fn record_label(&mut self, names: &[&str], location: i32) {
        if !self.collects_references() {
            return;
        }
        let (Some(scope), Some(function)) = (self.plpgsql(), self.function) else {
            return;
        };
        let Some(index) =
            scope.qualifying_label(names, &function.params, self.catalog, self.search_path)
        else {
            return;
        };
        self.record(Reference::Label {
            location,
            span: self.name_parts_span(location, 1),
            index,
        });
    }

    /// The name of a select list entry: its alias, or else the name Postgres chooses for it
    /// ([`FigureColname`]). Scalar subqueries the resolver has resolved are named after their
    /// first output column, which is also known when it is a `*`, as in `(select * from t)`.
    ///
    /// [`FigureColname`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_target.c#L1713
    pub(crate) fn target_name(&self, target: &protobuf::ResTarget) -> Option<String> {
        target_name_with(target, &|link| {
            let output = self.subquery_output(link.subselect.as_deref()?)?;
            Some(output.as_ref()?.first_column()?.name.clone())
        })
    }

    /// The statement text, if known.
    pub(crate) fn sql(&self) -> Option<&'a str> {
        self.sql
    }

    /// The tokens of the statement. It is scanned once, the first time they are needed, which for
    /// most statements is never: spans are only needed for findings and references.
    pub(crate) fn tokens(&self) -> Option<&Tokens<'a>> {
        self.tokens
            .get_or_init(|| self.sql.and_then(Tokens::scan))
            .as_ref()
    }

    /// Whether references are being collected.
    pub(crate) fn collects_references(&self) -> bool {
        self.references.is_some()
    }

    /// Records a reference, when references are being collected.
    pub(crate) fn record(&mut self, reference: Reference) {
        let Some(references) = self.references.as_mut() else {
            return;
        };
        // Some expressions are resolved more than once, e.g. VALUES rows in INSERT.
        if self
            .recorded
            .insert((reference.location(), std::mem::discriminant(&reference)))
        {
            references.push(reference);
        }
    }

    /// Whether the names looked up through the search path are being collected.
    pub(crate) fn collects_lookups(&self) -> bool {
        self.lookups.is_some()
    }

    /// Records a name looked up through the search path, when lookups are being collected.
    pub(crate) fn record_lookup(
        &mut self,
        kind: LookupKind,
        name: &str,
        location: i32,
        span: Option<TextRange>,
    ) {
        let Some(lookups) = self.lookups.as_mut() else {
            return;
        };
        // Some expressions are resolved more than once, e.g. VALUES rows in INSERT.
        if self.recorded_lookups.insert((location, kind)) {
            lookups.push(SearchPathLookup {
                kind,
                name: name.to_owned(),
                location,
                span,
            });
        }
    }

    /// Records that `call` resolves to `resolved`, when references are being collected.
    pub(crate) fn record_call(&mut self, call: &FuncCall, resolved: &ResolvedFunction) {
        let function = &resolved.function;
        if !self.collects_references() {
            return;
        }
        // SQL syntax like EXTRACT or TRIM doesn't pass the arguments in order.
        if call.funcformat() == CoercionForm::CoerceSqlSyntax {
            return;
        }
        let Some(signature) = function.signature.as_ref() else {
            return;
        };
        let parameters = &signature.arguments;
        let has_names = call
            .args
            .iter()
            .any(|arg| matches!(arg.node, Some(NodeEnum::NamedArgExpr(_))));
        // Without `VARIADIC` and named arguments, the arguments from the variadic parameter on
        // are its elements.
        let expanded = !call.func_variadic && !has_names && signature.variadic_element.is_some();
        let mut arguments = Vec::with_capacity(call.args.len());
        for (i, arg) in call.args.iter().enumerate() {
            let (parameter, named) = match arg.node.as_ref() {
                Some(NodeEnum::NamedArgExpr(named)) => (
                    parameters
                        .iter()
                        .position(|param| param.name.as_deref() == Some(named.name.as_str())),
                    true,
                ),
                _ if expanded => (Some(i.min(parameters.len().saturating_sub(1))), false),
                _ => (Some(i), false),
            };
            let Some(parameter) = parameter.filter(|&parameter| parameter < parameters.len())
            else {
                return;
            };
            arguments.push(ResolvedCallArgument { parameter, named });
        }
        // The type each argument is coerced to, with polymorphic parameters like `anyelement`
        // resolved from the other arguments.
        for (arg, target) in call.args.iter().zip(&resolved.arguments) {
            let value = match arg.node.as_ref() {
                Some(NodeEnum::NamedArgExpr(named)) => {
                    named.arg.as_deref().and_then(|arg| arg.node.as_ref())
                }
                value => value,
            };
            if let Some(Type::Named(target)) = target {
                self.record_enum_literal(value, target);
            }
        }
        self.record(Reference::Function {
            location: call.location,
            span: self.name_span(call.location),
            function: function.clone(),
            arguments,
        });
    }

    /// Records that the operator expression at `location` applies `operator`, when references
    /// are being collected.
    pub(crate) fn record_operator(&mut self, operator: &OperatorInfo, location: i32) {
        if !self.collects_references() {
            return;
        }
        self.record(Reference::Operator {
            location,
            span: self.operator_span(location),
            operator: operator.clone(),
        });
    }

    /// Records that the parameter `index` of the function is referenced by the first `parts`
    /// names of the name at `location`, when references are being collected.
    pub(crate) fn record_parameter(&mut self, index: usize, location: i32, parts: usize) {
        if !self.collects_references() {
            return;
        }
        self.record(Reference::Parameter {
            location,
            span: self.name_parts_span(location, parts),
            index,
        });
    }

    /// Records `node` if it is a string literal that is coerced to `target`, and `target` is an
    /// enum type.
    pub(crate) fn record_enum_literal(&mut self, node: Option<&NodeEnum>, target: &TypeId) {
        if !self.collects_references() {
            return;
        }
        let Some(NodeEnum::AConst(constant)) = node else {
            return;
        };
        if !matches!(constant.val, Some(protobuf::a_const::Val::Sval(_))) {
            return;
        }
        let Lookup::Found(type_info) = self.catalog.type_by_id(target) else {
            return;
        };
        if type_info.kind != Some(TypeKind::Enum) {
            return;
        }
        self.record(Reference::EnumLiteral {
            location: constant.location,
            span: self.literal_span(constant.location),
            type_info: TypeInfo::clone(&type_info),
        });
    }

    pub(crate) fn report(&mut self, kind: FindingKind, location: i32) {
        let span = self.name_span(location);
        self.report_with_span(kind, span);
    }

    pub(crate) fn report_with_span(&mut self, kind: FindingKind, span: Option<TextRange>) {
        // Some expressions are typed more than once, e.g. VALUES rows in INSERT.
        let finding = Finding { kind, span };
        if !self.findings.contains(&finding) {
            self.findings.push(finding);
        }
    }

    /// The span of the (possibly qualified) name starting at `location`.
    pub(crate) fn name_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::name_end)
    }

    /// The span of the (possibly qualified) type name starting at `location`, with all the words
    /// of multi-word types like `double precision`.
    pub(crate) fn type_name_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::type_name_end)
    }

    /// The span of the `*` or `t.*` starting at `location`.
    pub(crate) fn star_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::star_end)
    }

    /// The span of the select list entry starting at `location`, with its alias.
    pub(crate) fn target_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::target_end)
    }

    /// The span of the token starting at `location`.
    pub(crate) fn token_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::token_end)
    }

    /// The span of the first `parts` names of the qualified name starting at `location`, like
    /// `outer.r` of `outer.r.id`.
    pub(crate) fn name_parts_span(&self, location: i32, parts: usize) -> Option<TextRange> {
        self.span_to(location, |tokens, start| {
            tokens.name_parts_end(start, parts)
        })
    }

    /// The span of the keywords of the SQL construct starting at `location` that end with `last`,
    /// like `NOT IN`.
    pub(crate) fn construct_span(
        &self,
        location: i32,
        last: pgls_query::protobuf::Token,
    ) -> Option<TextRange> {
        let start = usize::try_from(location).ok()?;
        let end = self.tokens()?.construct_end(start, last)?;
        debug_assert!(
            self.sql
                .is_some_and(|sql| start < end && sql.get(start..end).is_some()),
            "span {start}..{end} outside the statement or not on character boundaries"
        );
        Some(TextRange::new(
            TextSize::try_from(start).ok()?,
            TextSize::try_from(end).ok()?,
        ))
    }

    /// The span of the operator token starting at `location`.
    pub(crate) fn operator_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::operator_end)
    }

    pub(crate) fn cast_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::cast_end)
    }

    /// The span of the string constant starting at `location`.
    pub(crate) fn literal_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::literal_end)
    }

    /// The alias `alias` after the (possibly qualified) name starting at `location`: its location
    /// and span, if it is written there.
    pub(crate) fn alias_location(&self, location: i32, alias: &str) -> Option<(i32, TextRange)> {
        let tokens = self.tokens()?;
        let (start, end) = tokens.alias_span(usize::try_from(location).ok()?)?;
        if tokens.identifier_at(start)?.name() != alias {
            return None;
        }
        Some((
            i32::try_from(start).ok()?,
            TextRange::new(
                TextSize::try_from(start).ok()?,
                TextSize::try_from(end).ok()?,
            ),
        ))
    }

    /// Records the alias of the FROM item named at `location`, when references are being
    /// collected.
    pub(crate) fn record_alias(
        &mut self,
        location: i32,
        alias: Option<&pgls_query::protobuf::Alias>,
    ) {
        if let Some(alias) = alias {
            self.record_alias_name(location, &alias.aliasname);
        }
    }

    /// Records the alias `name` that follows the name at `location`, like `o` in `OLD AS o`,
    /// when references are being collected.
    pub(crate) fn record_alias_name(&mut self, location: i32, name: &str) {
        if !self.collects_references() {
            return;
        }
        if let Some((location, span)) = self.alias_location(location, name) {
            self.record(Reference::Alias {
                location,
                span: Some(span),
                name: name.to_owned(),
            });
        }
    }

    /// The span of the first token of an expression starting at `location`.
    pub(crate) fn expression_span(&self, location: i32) -> Option<TextRange> {
        self.span_to(location, Tokens::expression_end)
    }

    fn span_to(
        &self,
        location: i32,
        end_fn: impl FnOnce(&Tokens<'a>, usize) -> Option<usize>,
    ) -> Option<TextRange> {
        let start = usize::try_from(location).ok()?;
        let end = end_fn(self.tokens()?, start)?;
        debug_assert!(
            self.sql
                .is_some_and(|sql| start < end && sql.get(start..end).is_some()),
            "span {start}..{end} outside the statement or not on character boundaries"
        );
        Some(TextRange::new(
            TextSize::try_from(start).ok()?,
            TextSize::try_from(end).ok()?,
        ))
    }

    /// Reports an unknown schema. Returns `true` if the schema is known to be missing.
    pub(crate) fn check_schema(&mut self, schema: &str, location: i32) -> bool {
        match self.catalog.schema(schema) {
            Lookup::Missing => {
                self.report(
                    FindingKind::UnknownSchema {
                        name: schema.to_owned(),
                    },
                    location,
                );
                true
            }
            Lookup::Unknown => false,
            Lookup::Found(()) => false,
        }
    }
}

//! The names in scope in the SQL statements and expressions of a PL/pgSQL function: its
//! variables, the labels of its blocks and loops, and how a name that is both a variable and a
//! column resolves.
//!
//! PL/pgSQL compiles a function into a tree of statements whose SQL is kept as text, and each
//! piece of SQL sees the names of the blocks it is in, declared before it ([`plpgsql_ns_lookup`]).
//! Postgres parses the SQL when the statement first runs, with hooks that resolve column
//! references to variables ([`resolve_column_ref`]).
//!
//! [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
//! [`resolve_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1253

use std::sync::Arc;

use pgls_catalog::typing::{Type, TypeId, normalize_type_name};
use pgls_catalog::{Behavior, Catalog, TypeInfo, TypeKind};
use pgls_query::protobuf::{
    CreateFunctionStmt, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlPromiseType, PLpgSqlResolveOption,
    PLpgSqlStmt, PLpgSqlTrigtype, PLpgSqlTypeType, PLpgSqlVar, TypeName,
    p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt,
};
use pgls_query::{CASE_VARIABLE_PREFIX, Identifier, NodeEnum, QualifiedName};
use pgls_query_ext::{
    function_body::{EmbeddedKind, EmbeddedStatement},
    plpgsql_body::{DeclaredVariable, PlpgsqlBody, VariableLocation},
};
use pgls_statement_splitter::plpgsql::{PlpgsqlDeclarationKind, PlpgsqlPieceKind, PlpgsqlSplit};
use pgls_text_size::TextRange;
use rustc_hash::FxHashMap;

use crate::{FunctionContext, FunctionParam, Reference};

/// The label of the names of a `DO` block, which Postgres names after
/// [`plpgsql_compile_inline`].
///
/// [`plpgsql_compile_inline`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L841
const DO_BLOCK_LABEL: &str = "inline_code_block";

/// What a name that is both a variable and a column of the statement resolves to, set by
/// `#variable_conflict` or the `plpgsql.variable_conflict` setting ([`plpgsql_post_column_ref`]).
///
/// [`plpgsql_post_column_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1183
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariableConflict {
    /// Postgres raises `42702 ambiguous_column`.
    Error,
    UseVariable,
    UseColumn,
}

impl VariableConflict {
    /// The value of the `plpgsql.variable_conflict` setting, like `use_column`. `Error`, its
    /// default, without a value, or for one that isn't valid, which Postgres replaces with the
    /// default when PL/pgSQL defines the setting ([`variable_conflict_options`]).
    ///
    /// [`variable_conflict_options`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_handler.c#L40
    pub fn of_setting(value: Option<&str>) -> Self {
        match value {
            Some(value) if value.eq_ignore_ascii_case("use_variable") => Self::UseVariable,
            Some(value) if value.eq_ignore_ascii_case("use_column") => Self::UseColumn,
            _ => Self::Error,
        }
    }
}

/// A variable of a PL/pgSQL function, other than a parameter: `FOUND`, `NEW`, `OLD` and the
/// `TG_` variables of triggers, and those that the body declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlpgsqlVariable {
    pub name: String,
    /// The line of the declaration, counted from the line of the opening `$$`. `0` for the
    /// variables PL/pgSQL declares itself, like `FOUND`, which are on no line of the body, and
    /// for those read from a body that doesn't compile, see [`FunctionContext::uncompiled_plpgsql`].
    pub lineno: i32,
    /// The index of the variable in [`PLpgSqlFunction::datums`].
    pub dno: usize,
    /// The variable's type in `pg_catalog`, like `int4` or `_text`, if it is certain. `None` for
    /// records, `NEW` and `OLD`, the `TG_` variables, `%TYPE` and `%ROWTYPE`, and any type outside
    /// `pg_catalog`, which libpg_query reads as `record` because it has no catalog. In a body that
    /// doesn't compile, the type as written.
    pub type_name: Option<String>,
    /// The type as the declaration writes it, like `int[]` or `users%rowtype`, see
    /// [`VariableLocation::declared_type`].
    pub declared_type: Option<String>,
    /// Whether PL/pgSQL compiled the variable as a record: declared `record`, with a row type,
    /// or, which libpg_query can't tell apart without a catalog, any other type outside
    /// `pg_catalog`. And `NEW`, `OLD`, and the record of a `FOR` loop over a cursor.
    pub record: bool,
    pub kind: PlpgsqlVariableKind,
    /// Where the variable's name is declared in the statement that creates the function, see
    /// [`VariableLocation::name`]. `None` for the variables PL/pgSQL declares itself, and if the
    /// body wasn't located.
    pub declaration: Option<TextRange>,
    /// The schema and name of the type that [`Self::declared_type`] names, which may be a
    /// composite type: the type, like `users`, or the relation of `%ROWTYPE`, like `users` of
    /// `users%rowtype`. Parsed once, where the variable is declared. `None` for the types
    /// that are no composite type, like those of [`Self::type_name`] or `record`, and arrays
    /// and `%TYPE`. See [`Self::row_type`].
    row_type_name: Option<(Option<String>, String)>,
}

/// What declares a variable of a PL/pgSQL function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlVariableKind {
    Variable,
    /// A variable declared `CONSTANT`.
    Constant,
    /// A cursor: a variable of type `refcursor`, or one declared with `CURSOR FOR`.
    Cursor,
    /// The variable of an integer `FOR` loop, or the record of a `FOR` loop over a cursor.
    LoopVariable,
    /// A variable that PL/pgSQL declares itself ([`plpgsql_compile_callback`]): `FOUND`, `NEW`,
    /// `OLD` and the `TG_` variables of triggers, the promised variables of event triggers, and
    /// `SQLSTATE` and `SQLERRM` in exception handlers.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L262
    Special,
}

impl PlpgsqlVariable {
    /// The variable that `var` declares, with its type if libpg_query knows it with certainty.
    fn of_var(dno: usize, var: &PLpgSqlVar) -> Self {
        // A type libpg_query couldn't resolve has no OID, like `users%rowtype` or `x%type`.
        let type_name = var.datatype.as_ref().and_then(|datatype| {
            (var.promise() == PLpgSqlPromiseType::PlpgsqlPromiseNone
                && datatype.typoid != 0
                && datatype.ttype() == PLpgSqlTypeType::PlpgsqlTtypeScalar
                && datatype.typtype != "p")
                .then(|| datatype.typname.clone())
        });
        let kind = if var.isconst {
            PlpgsqlVariableKind::Constant
        } else if var.cursor_explicit_expr.is_some()
            || var
                .datatype
                .as_ref()
                .is_some_and(|datatype| datatype.typname == "refcursor")
        {
            PlpgsqlVariableKind::Cursor
        } else {
            PlpgsqlVariableKind::Variable
        };
        Self {
            name: var.refname.clone(),
            lineno: var.lineno,
            dno,
            type_name,
            declared_type: None,
            record: false,
            kind,
            declaration: None,
            row_type_name: None,
        }
    }

    /// The variable's type, if it is certain, see [`Self::type_name`].
    pub fn type_in(&self, catalog: &Catalog, search_path: &[String]) -> Option<Type> {
        let info = catalog
            .type_(Some("pg_catalog"), self.type_name.as_deref()?, search_path)
            .found()?;
        if info.kind == Some(TypeKind::Pseudo) {
            return None;
        }
        info.id.map(Type::Named)
    }

    /// The composite type of the variable, if the declaration names one that the catalog
    /// knows: a composite type, like `v users`, or the row type of a relation, like
    /// `v users%rowtype` ([`plpgsql_parse_wordrowtype`]). PL/pgSQL compiles both as a record of
    /// that type. `None` for `record`, `NEW` and `OLD`, and any other type.
    ///
    /// Cost: a type lookup of [`Self::row_type_name`].
    ///
    /// [`plpgsql_parse_wordrowtype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1667
    pub(crate) fn row_type(&self, catalog: &Catalog, search_path: &[String]) -> Option<TypeInfo> {
        let (schema, name) = self.row_type_name.as_ref()?;
        catalog
            .type_(schema.as_deref(), name, search_path)
            .found()
            .filter(|info| info.kind == Some(TypeKind::Composite))
    }

    /// The schema and name of the type that the declared type names, see
    /// [`Self::row_type_name`]. A relation shares its name with its row type.
    ///
    /// Cost: a parse of the declared type, unless its type is certain.
    fn declared_row_type_name(&self) -> Option<(Option<String>, String)> {
        let declared = self.declared_type.as_deref()?;
        if self.type_name.is_some() || declared.eq_ignore_ascii_case("record") {
            return None;
        }
        let declared = match declared.rsplit_once('%') {
            Some((relation, suffix)) if suffix.trim().eq_ignore_ascii_case("rowtype") => {
                relation.trim()
            }
            _ => declared,
        };
        let type_name = FunctionContext::parse_declared_type(declared)?;
        let name = QualifiedName::of(&type_name.names)?;
        Some((name.schema.map(str::to_owned), name.name.to_owned()))
    }
}

/// The names that a PL/pgSQL function declares, shared by the scopes of its expressions.
#[derive(Debug, PartialEq, Eq)]
pub struct PlpgsqlNames {
    /// The variables of the function besides its parameters, in the order of their declaration.
    pub variables: Vec<PlpgsqlVariable>,
    /// The blocks of names: of the function, of each block, loop over a variable it declares,
    /// exception section, and of the arguments of cursors. Each block's parent comes before it.
    blocks: Vec<Block>,
    /// The names that `ALIAS FOR` declarations give to variables, which libpg_query's tree
    /// doesn't keep. `None` without the body's text, so that any name may be one.
    aliases: Option<Vec<PlpgsqlAlias>>,
    /// What the body's `#variable_conflict` option sets, if it has one. Otherwise the
    /// `plpgsql.variable_conflict` setting applies.
    pub variable_conflict: Option<VariableConflict>,
    /// Whether the function is a trigger function for `INSERT`, `UPDATE` and `DELETE`.
    pub dml_trigger: bool,
}

/// A `name ALIAS FOR target` declaration ([`decl_aliasitem`]).
///
/// [`decl_aliasitem`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L618
#[derive(Debug, PartialEq, Eq)]
struct PlpgsqlAlias {
    name: String,
    /// The last name of the target, like `x` of `outer.x`, or a parameter `$n`. `None` if the
    /// declaration has no target.
    target: Option<String>,
}

/// The names of a PL/pgSQL function and the scope of each of its expressions, see
/// [`PlpgsqlNames::of`].
#[derive(Debug)]
pub struct PlpgsqlScopes<'f> {
    pub names: Arc<PlpgsqlNames>,
    /// One context per expression of [`PLpgSqlFunction::expressions`], in that order.
    pub expressions: Vec<(&'f PLpgSqlExpr, FunctionContext)>,
}

impl PlpgsqlNames {
    /// The names of the PL/pgSQL function of `body`, the body of `stmt`, with the scope of each
    /// of its expressions, see [`FunctionContext::plpgsql`], whose `locations` it takes. `None` if
    /// `stmt` is no `CREATE FUNCTION`, `CREATE PROCEDURE` or `DO`, the body doesn't compile, or a
    /// parameter can't be read.
    pub fn of<'f>(
        stmt: &NodeEnum,
        body: &'f PlpgsqlBody,
        locations: &[VariableLocation<'_>],
    ) -> Option<PlpgsqlScopes<'f>> {
        let function = body.function()?;
        let (function_name, params, volatility) = FunctionContext::plpgsql_signature(stmt)?;
        let (names, scopes) = PlpgsqlNamesBuilder::build(
            function,
            &function_name,
            params.len(),
            Some((body.split(), body.value())),
            locations,
        );
        let names = Arc::new(names);
        let expressions = scopes
            .into_iter()
            .map(|(expr, block, declared_before)| {
                let context = FunctionContext {
                    function_name: function_name.clone(),
                    params: params.clone(),
                    plpgsql: Some(PlpgsqlScope {
                        names: names.clone(),
                        block,
                        declared_before,
                        trigger_row: None,
                    }),
                    volatility,
                };
                (expr, context)
            })
            .collect();
        Some(PlpgsqlScopes { names, expressions })
    }

    /// The variables that the body declares, in its blocks, as the variable of an integer or
    /// cursor `FOR` loop and as the arguments of a cursor, in the order of their blocks. Each comes
    /// with the variable of the same name of an enclosing block declared before it that it
    /// shadows, the innermost one, if there is one: one the body declares, or one that PL/pgSQL
    /// declares, like `FOUND` or the `SQLERRM` of an exception handler. Postgres warns about them with
    /// `plpgsql.extra_warnings = 'shadowed_variables'` ([`decl_varname`]). Parameters are not
    /// variables here, see [`FunctionContext::params`].
    ///
    /// Cost: O(variables × depth of the blocks).
    ///
    /// [`decl_varname`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L713
    pub fn declared_variables(&self) -> Vec<(&PlpgsqlVariable, Option<&PlpgsqlVariable>)> {
        let by_name: FxHashMap<(usize, &str), usize> = self
            .blocks
            .iter()
            .enumerate()
            .flat_map(|(index, block)| {
                block.variables.iter().filter_map(move |&variable| {
                    let name = self.variables.get(variable)?.name.as_str();
                    Some(((index, name), variable))
                })
            })
            .collect();
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| !block.implicit)
            .flat_map(|(index, block)| {
                block
                    .variables
                    .iter()
                    .map(move |&variable| (index, variable))
            })
            .filter_map(|(index, variable)| {
                let declared = self.variables.get(variable)?;
                let shadowed = self
                    .enclosing(index)
                    .skip(1)
                    .find_map(|(outer, _)| by_name.get(&(outer, declared.name.as_str())))
                    .and_then(|&shadowed| self.variables.get(shadowed))
                    // The arguments of a cursor see only the variables of its block declared
                    // before them.
                    .filter(|shadowed| shadowed.dno < declared.dno);
                Some((declared, shadowed))
            })
            .collect()
    }

    /// The block at `index` and the blocks around it, innermost first, with their indices.
    fn enclosing(&self, index: usize) -> impl Iterator<Item = (usize, &Block)> {
        let mut next = Some(index);
        std::iter::from_fn(move || {
            let index = next?;
            let block = self.blocks.get(index)?;
            // Parents come before their children, so the walk ends.
            debug_assert!(block.parent.is_none_or(|parent| parent < index));
            next = block.parent;
            Some((index, block))
        })
    }
}

impl PlpgsqlNames {
    /// The names of the variables where they are declared, as references to the variables, in
    /// the statement that creates the function, see [`PlpgsqlVariable::declaration`].
    pub fn declarations(&self) -> impl Iterator<Item = Reference> + '_ {
        self.variables
            .iter()
            .enumerate()
            .filter_map(|(index, variable)| {
                let span = variable.declaration?;
                Some(Reference::Variable {
                    location: i32::try_from(u32::from(span.start())).ok()?,
                    span: Some(span),
                    index,
                })
            })
    }
}

/// The names of a block, loop or exception section.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    parent: Option<usize>,
    label: Option<String>,
    /// Indices into [`PlpgsqlNames::variables`].
    variables: Vec<usize>,
    /// Whether PL/pgSQL declares the variables itself: those of the function, like `FOUND`, of
    /// an exception section and of a `CASE` with a test expression. The others are declared by
    /// the body, in a block, as the variable of a loop or as the arguments of a cursor.
    implicit: bool,
}

/// The names in scope at one expression of a PL/pgSQL function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlpgsqlScope {
    pub names: Arc<PlpgsqlNames>,
    /// The innermost block of names around the expression.
    block: usize,
    /// Only variables with a lower `dno` are declared before the expression: the default value
    /// of a variable only sees the variables declared before it in its block.
    declared_before: usize,
    /// The row type of `NEW` and `OLD`, if the caller knows the table of the triggers that run
    /// the function, see [`FunctionContext::with_trigger_row`].
    trigger_row: Option<TypeId>,
}

/// What a name in a PL/pgSQL expression can mean besides a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlpgsqlName {
    /// The variable at this index of [`PlpgsqlNames::variables`].
    Variable(usize),
    /// A name that an `ALIAS FOR` declaration may give to any variable.
    Alias,
}

impl PlpgsqlScope {
    /// The scope of the dynamic SQL of a PL/pgSQL function, like `select 1` in
    /// `EXECUTE 'select 1'`, which Postgres parses when the statement runs, without the names of
    /// the function ([`exec_dynquery_with_params`]).
    ///
    /// [`exec_dynquery_with_params`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L8959
    fn without_names() -> Self {
        Self {
            names: Arc::new(PlpgsqlNames {
                variables: Vec::new(),
                blocks: Vec::new(),
                aliases: Some(Vec::new()),
                variable_conflict: None,
                dml_trigger: false,
            }),
            block: 0,
            declared_before: 0,
            trigger_row: None,
        }
    }

    /// The blocks around the expression, innermost first.
    fn blocks(&self) -> impl Iterator<Item = &Block> {
        self.names.enclosing(self.block).map(|(_, block)| block)
    }

    /// The variable named `name` in `block`, if declared before the expression.
    fn variable_in(&self, block: &Block, name: &str) -> Option<usize> {
        block.variables.iter().copied().find(|&index| {
            self.names.variables.get(index).is_some_and(|variable| {
                variable.name == name && variable.dno < self.declared_before
            })
        })
    }

    /// What `name` means as an unqualified name: the innermost variable of that name, or else
    /// an alias. Parameters are in the function's outermost block, so a variable shadows them;
    /// the caller looks them up when this returns `None`.
    pub(crate) fn lookup(&self, name: &str) -> Option<PlpgsqlName> {
        self.blocks()
            .find_map(|block| self.variable_in(block, name))
            .map(PlpgsqlName::Variable)
            .or_else(|| self.may_be_alias(name).then_some(PlpgsqlName::Alias))
    }

    /// The variable that the unqualified `name` certainly means at the expression. `None` if it
    /// means none, like a parameter, or may be an `ALIAS FOR` another one.
    pub fn variable_named(&self, name: &str) -> Option<&PlpgsqlVariable> {
        if self.may_be_alias(name) {
            return None;
        }
        let index = self
            .blocks()
            .find_map(|block| self.variable_in(block, name))?;
        self.variable(index)
    }

    /// The variable `name` of the block labelled `label`, as in `label.name`. `None` if no
    /// enclosing block has the label, or it has no such variable.
    pub(crate) fn labelled_variable(&self, label: &str, name: &str) -> Option<usize> {
        let block = self
            .blocks()
            .find(|block| block.label.as_deref() == Some(label))?;
        self.variable_in(block, name)
    }

    /// Whether an enclosing block or loop has the label `label`.
    pub(crate) fn has_label(&self, label: &str) -> bool {
        self.blocks()
            .any(|block| block.label.as_deref() == Some(label))
    }

    /// The variables that an unqualified name at the expression can refer to, innermost block
    /// first: of each name the innermost one, declared before the expression. Leaves out the
    /// variable that a `CASE` compares its `WHEN` values with ([`make_case`]), which no name in
    /// the body can refer to, and the names of `ALIAS FOR` declarations.
    ///
    /// Cost: O(variables of the enclosing blocks).
    ///
    /// [`make_case`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4041
    pub fn visible_variables(&self) -> Vec<&PlpgsqlVariable> {
        let mut names = std::collections::HashSet::new();
        self.blocks()
            .flat_map(|block| &block.variables)
            .filter_map(|&index| self.names.variables.get(index))
            .filter(|variable| {
                variable.dno < self.declared_before
                    && !variable.name.starts_with(CASE_VARIABLE_PREFIX)
                    && names.insert(variable.name.as_str())
            })
            .collect()
    }

    /// The variables named `name` declared before the expression in the blocks around it,
    /// innermost first: those that `name` may read, unqualified or qualified with the label of
    /// their block, which can name a variable that an inner one shadows.
    pub(crate) fn variables_named<'s>(
        &'s self,
        name: &'s str,
    ) -> impl Iterator<Item = &'s PlpgsqlVariable> + 's {
        self.blocks()
            .flat_map(|block| &block.variables)
            .filter_map(|&index| self.names.variables.get(index))
            .filter(move |variable| variable.name == name && variable.dno < self.declared_before)
    }

    /// Whether `name` may be a name that an `ALIAS FOR` declaration gives to a variable, which
    /// libpg_query's tree doesn't keep. Any name may be one without the body's text.
    pub(crate) fn may_be_alias(&self, name: &str) -> bool {
        self.names
            .aliases
            .as_ref()
            .is_none_or(|aliases| aliases.iter().any(|alias| alias.name == name))
    }

    /// The name that the alias `name` stands for, like `x` of `a ALIAS FOR outer.x`, or `$1`,
    /// following an alias of an alias. `None` if `name` may be an alias of a name that isn't
    /// known, or isn't one. The target may be any variable of that name in scope at the alias.
    pub(crate) fn alias_target<'s>(&'s self, name: &'s str) -> Option<&'s str> {
        let aliases = self.names.aliases.as_ref()?;
        let mut name = name;
        // Each step follows one alias, so more steps than aliases is a cycle.
        for _ in 0..=aliases.len() {
            let alias = aliases.iter().find(|alias| alias.name == name)?;
            let target = alias.target.as_deref()?;
            if !aliases.iter().any(|alias| alias.name == target) {
                return Some(target);
            }
            name = target;
        }
        None
    }

    pub(crate) fn variable(&self, index: usize) -> Option<&PlpgsqlVariable> {
        self.names.variables.get(index)
    }

    /// The composite type of the record variable at `index`, if it is certain: `NEW` and `OLD`
    /// have the row type of the table of the triggers, if the caller knows it, the others the
    /// type their declaration names, see [`PlpgsqlVariable::row_type`].
    pub(crate) fn row_type(
        &self,
        index: usize,
        catalog: &Catalog,
        search_path: &[String],
    ) -> Option<TypeInfo> {
        let variable = self.variable(index)?;
        // The only records that PL/pgSQL declares itself.
        if variable.kind == PlpgsqlVariableKind::Special && variable.record {
            return catalog.type_by_id(self.trigger_row.as_ref()?).found();
        }
        variable.row_type(catalog, search_path)
    }
}

impl FunctionContext {
    /// The PL/pgSQL function of `body`, the body of `stmt` (its `CREATE FUNCTION`,
    /// `CREATE PROCEDURE` or `DO`), with the names in scope at each of its expressions: one
    /// context per expression of [`PLpgSqlFunction::expressions`], in that order. `None` if `stmt`
    /// is none of these, the body doesn't compile, or a parameter can't be read.
    ///
    /// Every parameter is in scope, `OUT` and `TABLE` ones too, by name and as `$n`, counted over
    /// all of them ([`plpgsql_compile_callback`]). So are the variables of the enclosing blocks
    /// declared before the expression, the variable of an enclosing integer or cursor `FOR`
    /// loop, `SQLSTATE` and `SQLERRM` in exception handlers, and the arguments of a cursor in its
    /// query.
    ///
    /// `locations` are where the datums of `function` are declared in `stmt`'s text, by `dno`,
    /// see [`PlpgsqlBody::locate`]; empty if they weren't located.
    ///
    /// Cost: one walk over the statements, a pass over the split of the body for `ALIAS FOR`
    /// and `#variable_conflict` ([`PlpgsqlSplit`]), and a parse of the declared type of each
    /// variable whose type libpg_query doesn't know, see [`PlpgsqlVariable::row_type`]; the
    /// contexts share the names, so each costs a copy of the parameters.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L262
    pub fn plpgsql<'f>(
        stmt: &NodeEnum,
        body: &'f PlpgsqlBody,
        locations: &[VariableLocation<'_>],
    ) -> Option<Vec<(&'f PLpgSqlExpr, FunctionContext)>> {
        PlpgsqlNames::of(stmt, body, locations).map(|scopes| scopes.expressions)
    }

    /// The context with `row` as the type of `NEW` and `OLD` of a trigger function: the row
    /// type of the table of the triggers that run it, which only the statements of the file and
    /// the database's triggers tell.
    ///
    /// Cost: a copy of the parameters.
    pub fn with_trigger_row(&self, row: TypeId) -> Self {
        let mut context = self.clone();
        if let Some(scope) = &mut context.plpgsql {
            scope.trigger_row = Some(row);
        }
        context
    }

    /// The statements and expressions of `body`, the PL/pgSQL body of `stmt`, where
    /// [`PlpgsqlBody::locate`] found them, in source order, each with the names in scope at it,
    /// see [`Self::plpgsql`]. Expressions that aren't statements are `SELECT`s of their value, see
    /// [`EmbeddedStatement::into_select`]. The statements of constant dynamic SQL see none of the
    /// function's names or parameters, see [`EmbeddedKind::PlpgsqlDynamicStatement`]. The context
    /// is `None` where [`Self::plpgsql`] can't read the function. Empty if the body doesn't
    /// compile.
    ///
    /// Cost: O(body) to locate the expressions, and [`Self::plpgsql`].
    pub fn plpgsql_statements(
        stmt: &NodeEnum,
        body: &PlpgsqlBody,
    ) -> Vec<(EmbeddedStatement, Option<FunctionContext>)> {
        let Some(function) = body.function() else {
            return Vec::new();
        };
        let locations = body.locate(function);
        let mut contexts: FxHashMap<*const PLpgSqlExpr, FunctionContext> =
            Self::plpgsql(stmt, body, &locations.variables)
                .unwrap_or_default()
                .into_iter()
                .map(|(expr, context)| (std::ptr::from_ref(expr), context))
                .collect();
        let dynamic = contexts.values().next().map(|context| FunctionContext {
            function_name: context.function_name.clone(),
            params: Vec::new(),
            plpgsql: Some(PlpgsqlScope::without_names()),
            // The function runs the dynamic SQL, with its volatility.
            volatility: context.volatility,
        });
        locations
            .into_embedded()
            .into_iter()
            .map(|(expr, embedded)| {
                let context = match embedded.kind {
                    EmbeddedKind::PlpgsqlDynamicStatement => dynamic.clone(),
                    _ => contexts.remove(&std::ptr::from_ref(expr)),
                };
                (embedded, context)
            })
            .collect()
    }

    /// The type of each datum of the PL/pgSQL function `function`, compiled from `stmt` (its
    /// `CREATE FUNCTION`, `CREATE PROCEDURE` or `DO`), by `dno`: of its parameters, of the
    /// variables whose type is certain, see [`PlpgsqlVariable::type_name`], of the variables
    /// declared with a type that libpg_query doesn't know, like a domain, by its name, and of the
    /// records declared with a composite type by its name, like `v users`, which PL/pgSQL
    /// compiles as a record of that type ([`build_datatype`]). `locations` are where the datums are declared,
    /// by `dno`, see [`PlpgsqlBody::locate`]; without them, records have no type. `None` for the
    /// others, like `record`, `%ROWTYPE` and rows. Empty if `stmt` is none of these or a
    /// parameter can't be read.
    ///
    /// Cost: a type lookup per parameter and variable, and a parse of the type of each record.
    ///
    /// [`build_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L2068
    pub fn plpgsql_datum_types(
        stmt: &NodeEnum,
        function: &PLpgSqlFunction,
        locations: &[VariableLocation<'_>],
        catalog: &Catalog,
        search_path: &[String],
    ) -> Vec<Option<Type>> {
        let Some((_, params, _)) = Self::plpgsql_signature(stmt) else {
            return Vec::new();
        };
        function
            .datums
            .iter()
            .enumerate()
            .map(|(dno, datum)| match (params.get(dno), &datum.node) {
                // The parameters are the first datums.
                (Some(param), _) => param.type_in(catalog, search_path),
                (None, Some(Datum::Var(var))) => {
                    PlpgsqlVariable::of_var(dno, var)
                        .type_in(catalog, search_path)
                        .or_else(|| {
                            // A type outside `pg_catalog`, which libpg_query doesn't know.
                            let declared = locations.get(dno)?.declared_type.as_deref()?;
                            let (id, kind) = Self::declared_type(declared, catalog, search_path)?;
                            (var.datatype.as_ref()?.typoid == 0
                                && !matches!(kind, Some(TypeKind::Composite | TypeKind::Pseudo)))
                            .then_some(Type::Named(id))
                        })
                }
                // libpg_query compiles an unqualified type it doesn't know as `record`, like a
                // domain of the file: the type as written tells.
                (None, Some(Datum::Rec(_))) => {
                    let declared = locations.get(dno)?.declared_type.as_deref()?;
                    let (id, kind) = Self::declared_type(declared, catalog, search_path)?;
                    (kind.is_some() && kind != Some(TypeKind::Pseudo)).then_some(Type::Named(id))
                }
                (None, _) => None,
            })
            .collect()
    }

    /// The type that `declared`, the type of a variable as written, names, like `users` or
    /// `public.pos_int`, with its kind. `None` for `%TYPE` and `%ROWTYPE`, arrays, and names that
    /// aren't certain.
    fn declared_type(
        declared: &str,
        catalog: &Catalog,
        search_path: &[String],
    ) -> Option<(TypeId, Option<TypeKind>)> {
        let type_name = Self::parse_declared_type(declared)?;
        let id = normalize_type_name(catalog, &type_name, search_path).0?;
        let kind = catalog.type_by_id(&id).found()?.kind;
        Some((id, kind))
    }

    /// `declared`, the type of a variable as written, parsed. `None` for `%TYPE` and
    /// `%ROWTYPE`, arrays, and text that isn't a type.
    fn parse_declared_type(declared: &str) -> Option<TypeName> {
        if declared.contains(['%', '[']) {
            return None;
        }
        let root = pgls_query::parse(&format!("select null::{declared}"))
            .ok()?
            .into_root()?;
        let NodeEnum::SelectStmt(select) = root else {
            return None;
        };
        let target = match select.target_list.into_iter().next()?.node? {
            NodeEnum::ResTarget(target) => target.val?.node?,
            _ => return None,
        };
        let NodeEnum::TypeCast(cast) = target else {
            return None;
        };
        cast.type_name
            .filter(|type_name| type_name.array_bounds.is_empty())
    }

    /// The PL/pgSQL function of `stmt`, whose body `body` doesn't compile, with the names in scope
    /// at a statement of it that were read from its split, see [`PlpgsqlBody::uncompiled_at`]: its
    /// parameters, `FOUND`, and the variables of `blocks`, the blocks around the statement,
    /// outermost first, with the types as written. `None` if `stmt` isn't a `CREATE FUNCTION`,
    /// `CREATE PROCEDURE` or `DO`, or a parameter can't be read.
    ///
    /// Only completions use it: the walk and the rules only see bodies that compile.
    ///
    /// Cost: O(variables + declarations of the body).
    pub fn uncompiled_plpgsql(
        stmt: &NodeEnum,
        body: &PlpgsqlBody,
        blocks: Vec<Vec<DeclaredVariable>>,
    ) -> Option<FunctionContext> {
        let (function_name, params, volatility) = Self::plpgsql_signature(stmt)?;
        let mut variables = vec![PlpgsqlVariable {
            name: "found".to_owned(),
            lineno: 0,
            dno: 0,
            type_name: Some("bool".to_owned()),
            declared_type: None,
            record: false,
            kind: PlpgsqlVariableKind::Special,
            declaration: None,
            row_type_name: None,
        }];
        let mut scopes = vec![Block {
            parent: None,
            label: Some(function_name.clone()),
            variables: vec![0],
            implicit: true,
        }];
        for block in blocks {
            let parent = scopes.len() - 1;
            let mut indices = Vec::with_capacity(block.len());
            for DeclaredVariable { name, type_name } in block {
                indices.push(variables.len());
                // Cursors have no type as written.
                let kind = if type_name.is_some() {
                    PlpgsqlVariableKind::Variable
                } else {
                    PlpgsqlVariableKind::Cursor
                };
                variables.push(PlpgsqlVariable {
                    name,
                    lineno: 0,
                    dno: variables.len(),
                    declared_type: type_name.clone(),
                    type_name,
                    record: false,
                    kind,
                    declaration: None,
                    row_type_name: None,
                });
            }
            scopes.push(Block {
                parent: Some(parent),
                label: None,
                variables: indices,
                implicit: false,
            });
        }
        let block = scopes.len() - 1;
        let names = PlpgsqlNames {
            variables,
            blocks: scopes,
            aliases: Some(PlpgsqlNamesBuilder::aliases(body.split(), body.value())),
            // Only completions read these names, and they don't depend on it.
            variable_conflict: None,
            dml_trigger: false,
        };
        Some(FunctionContext {
            function_name,
            params,
            plpgsql: Some(PlpgsqlScope {
                names: Arc::new(names),
                block,
                declared_before: usize::MAX,
                trigger_row: None,
            }),
            volatility,
        })
    }

    /// The name, the parameters and the volatility (see [`FunctionContext::volatility`]) of the
    /// PL/pgSQL function of `stmt`: its `CREATE FUNCTION`, `CREATE PROCEDURE` or `DO`. `None` for
    /// other statements, or if a parameter can't be read.
    fn plpgsql_signature(
        stmt: &NodeEnum,
    ) -> Option<(String, Vec<FunctionParam>, Option<Behavior>)> {
        match stmt {
            NodeEnum::CreateFunctionStmt(n) => {
                let params = n
                    .parameters
                    .iter()
                    .map(|param| match &param.node {
                        Some(NodeEnum::FunctionParameter(param)) => FunctionParam::of(param),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((Self::name_of(n)?, params, Self::volatility_of(n)))
            }
            NodeEnum::DoStmt(_) => Some((DO_BLOCK_LABEL.to_owned(), Vec::new(), None)),
            _ => None,
        }
    }

    fn name_of(n: &CreateFunctionStmt) -> Option<String> {
        Some(QualifiedName::of(&n.funcname)?.name.to_owned())
    }
}

/// Builds the [`PlpgsqlNames`] of a function and the scope of each of its expressions.
struct PlpgsqlNamesBuilder<'f> {
    function: &'f PLpgSqlFunction,
    variables: Vec<PlpgsqlVariable>,
    /// The index in `variables` of each datum that is a variable.
    variable_of_dno: Vec<Option<usize>>,
    blocks: Vec<Block>,
    /// The block whose declarations declare each datum.
    block_of_dno: Vec<Option<usize>>,
}

/// An expression, the innermost block of names around it, and the `dno` below which variables
/// are declared before it.
type ExprScope<'f> = (&'f PLpgSqlExpr, usize, usize);

impl<'f> PlpgsqlNamesBuilder<'f> {
    /// `label` is the label of the function's own names, its name. `params` is the number of
    /// parameters, which are the first datums. `body` is the split of the body and its text.
    /// `locations` are where the datums are declared, by `dno`.
    fn build(
        function: &'f PLpgSqlFunction,
        label: &str,
        params: usize,
        body: Option<(&PlpgsqlSplit, &str)>,
        locations: &[VariableLocation<'_>],
    ) -> (PlpgsqlNames, Vec<ExprScope<'f>>) {
        let mut variables = Vec::new();
        let mut variable_of_dno = Vec::with_capacity(function.datums.len());
        for (dno, datum) in function.datums.iter().enumerate() {
            let variable = match &datum.node {
                // Parameters are `FunctionContext::params`.
                _ if dno < params => None,
                Some(Datum::Var(var)) => Some(PlpgsqlVariable::of_var(dno, var)),
                Some(Datum::Rec(rec)) => Some(PlpgsqlVariable {
                    name: rec.refname.clone(),
                    lineno: rec.lineno,
                    dno,
                    type_name: None,
                    declared_type: None,
                    record: true,
                    kind: PlpgsqlVariableKind::Variable,
                    declaration: None,
                    row_type_name: None,
                }),
                // Rows are the targets of `INTO` lists, of `OUT` parameters and the arguments
                // of cursors, never in scope by name. Fields are reached through their record.
                Some(Datum::Row(_) | Datum::Recfield(_)) | None => None,
            };
            variable_of_dno.push(variable.map(|mut variable| {
                if let Some(location) = locations.get(dno) {
                    variable.declaration = location.name;
                    variable.declared_type.clone_from(&location.declared_type);
                    variable.row_type_name = variable.declared_row_type_name();
                }
                variables.push(variable);
                variables.len() - 1
            }));
        }
        let mut builder = Self {
            function,
            variables,
            variable_of_dno,
            blocks: Vec::new(),
            block_of_dno: vec![None; function.datums.len()],
        };
        let scopes = builder.walk(label);
        let names = PlpgsqlNames {
            variables: builder.variables,
            blocks: builder.blocks,
            aliases: body.map(|(split, body)| Self::aliases(split, body)),
            dml_trigger: function.fn_is_trigger() == PLpgSqlTrigtype::PlpgsqlDmlTrigger,
            variable_conflict: match function.resolve_option() {
                PLpgSqlResolveOption::PlpgsqlResolveVariable => Some(VariableConflict::UseVariable),
                PLpgSqlResolveOption::PlpgsqlResolveColumn => Some(VariableConflict::UseColumn),
                // libpg_query compiles with the setting's default, `error`, so only the body
                // tells whether the option sets it.
                PLpgSqlResolveOption::PlpgsqlResolveError
                | PLpgSqlResolveOption::PlpgsqlResolveOptionUndefined => body
                    .is_some_and(|(split, body)| Self::sets_variable_conflict(split, body))
                    .then_some(VariableConflict::Error),
            },
        };
        (names, scopes)
    }

    /// Adds a block of names with these datums, and returns its index. `implicit`: see
    /// [`Block::implicit`].
    fn push_block(
        &mut self,
        parent: Option<usize>,
        label: &str,
        dnos: impl IntoIterator<Item = usize>,
        implicit: bool,
    ) -> usize {
        let index = self.blocks.len();
        let variables = dnos
            .into_iter()
            .filter_map(|dno| {
                if let Some(block) = self.block_of_dno.get_mut(dno) {
                    *block = Some(index);
                }
                self.variable_of_dno.get(dno).copied().flatten()
            })
            .collect();
        self.blocks.push(Block {
            parent,
            label: (!label.is_empty()).then(|| label.to_owned()),
            variables,
            implicit,
        });
        index
    }

    fn dno(varno: i32) -> Option<usize> {
        usize::try_from(varno).ok()
    }

    /// Sets the kind of the variables of the datums `varnos`.
    fn set_kind(&mut self, varnos: &[i32], kind: PlpgsqlVariableKind) {
        for &varno in varnos {
            let index = Self::dno(varno).and_then(|dno| self.variable_of_dno.get(dno).copied());
            if let Some(variable) = index.flatten().and_then(|i| self.variables.get_mut(i)) {
                variable.kind = kind;
            }
        }
    }

    /// The datums of the arguments of each cursor variable, by the cursor's `dno`.
    fn cursor_arguments(&self) -> Vec<(usize, Vec<usize>)> {
        self.function
            .datums
            .iter()
            .enumerate()
            .filter_map(|(dno, datum)| {
                let Some(Datum::Var(var)) = &datum.node else {
                    return None;
                };
                var.cursor_explicit_expr.as_ref()?;
                let row = self
                    .function
                    .datums
                    .get(Self::dno(var.cursor_explicit_argrow)?)?;
                let Some(Datum::Row(row)) = &row.node else {
                    return None;
                };
                let arguments = row
                    .fields
                    .iter()
                    .filter_map(|field| Self::dno(field.varno))
                    .collect();
                Some((dno, arguments))
            })
            .collect()
    }

    /// Walks the statements in the order of [`PLpgSQLFunction::statements`], and returns the
    /// expressions in the order of [`PLpgSQLFunction::expressions`] with their scopes.
    fn walk(&mut self, label: &str) -> Vec<ExprScope<'f>> {
        let function = self.function;
        // The function's own names: `FOUND`, and `NEW`, `OLD` and the `TG_` variables of
        // triggers ([`plpgsql_compile_callback`]). Its parameters are looked up after them.
        let mut own = vec![function.found_varno];
        if function.fn_is_trigger() == PLpgSqlTrigtype::PlpgsqlDmlTrigger {
            own.extend([function.new_varno, function.old_varno]);
        }
        let promises = function
            .datums
            .iter()
            .enumerate()
            .filter_map(|(dno, datum)| match &datum.node {
                Some(Datum::Var(var))
                    if var.promise() != PLpgSqlPromiseType::PlpgsqlPromiseNone
                        && var.promise() != PLpgSqlPromiseType::PlpgsqlPromiseTypeUndefined =>
                {
                    i32::try_from(dno).ok()
                }
                _ => None,
            });
        own.extend(promises);
        self.set_kind(&own, PlpgsqlVariableKind::Special);
        let root = self.push_block(None, label, own.into_iter().filter_map(Self::dno), true);

        // Cursor arguments are declared in the block of the cursor, but only its query sees
        // them.
        let cursors = self.cursor_arguments();
        let arguments: Vec<usize> = cursors
            .iter()
            .flat_map(|(_, arguments)| arguments.iter().copied())
            .collect();

        let mut statements = Vec::new();
        let mut stack: Vec<(&'f PLpgSqlStmt, usize)> = Vec::new();
        if let Some(action) = &function.action {
            let (body, handlers) = self.push_block_of(root, action, &arguments);
            self.push_children(
                &mut stack,
                action.body.iter(),
                body,
                action.exceptions.iter().flat_map(|block| &block.exc_list),
                handlers,
            );
        }
        while let Some((stmt, block)) = stack.pop() {
            // A `CASE` with an expression compares it as the variable `__Case__Variable_<n>__`
            // in its `WHEN` expressions ([`make_case`]).
            //
            // [`make_case`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L4041
            let expr_block = match &stmt.node {
                Some(Stmt::StmtCase(n)) if n.t_expr.is_some() => {
                    self.push_block(Some(block), "", Self::dno(n.t_varno), true)
                }
                _ => block,
            };
            statements.extend(
                stmt.expressions()
                    .into_iter()
                    .map(|expr| (expr, expr_block, usize::MAX)),
            );
            match &stmt.node {
                Some(Stmt::StmtBlock(n)) => {
                    let (body, handlers) = self.push_block_of(block, n, &arguments);
                    self.push_children(
                        &mut stack,
                        n.body.iter(),
                        body,
                        n.exceptions.iter().flat_map(|block| &block.exc_list),
                        handlers,
                    );
                }
                // The loop variable of an integer or cursor `FOR` is declared by the loop.
                Some(Stmt::StmtFori(n)) => {
                    self.set_kind(&[n.var_dno], PlpgsqlVariableKind::LoopVariable);
                    let loop_ = self.push_block(Some(block), &n.label, Self::dno(n.var_dno), false);
                    self.push_children(&mut stack, n.body.iter(), loop_, [].iter(), loop_);
                }
                Some(Stmt::StmtForc(n)) => {
                    self.set_kind(&[n.var_dno], PlpgsqlVariableKind::LoopVariable);
                    let loop_ = self.push_block(Some(block), &n.label, Self::dno(n.var_dno), false);
                    self.push_children(&mut stack, n.body.iter(), loop_, [].iter(), loop_);
                }
                Some(
                    Stmt::StmtLoop(_)
                    | Stmt::StmtWhile(_)
                    | Stmt::StmtFors(_)
                    | Stmt::StmtForeachA(_)
                    | Stmt::StmtDynfors(_),
                ) => {
                    let loop_ =
                        self.push_block(Some(block), stmt.label().unwrap_or_default(), [], false);
                    let children = stmt.children();
                    stack.extend(children.into_iter().rev().map(|child| (child, loop_)));
                }
                _ => {
                    let children = stmt.children();
                    stack.extend(children.into_iter().rev().map(|child| (child, block)));
                }
            }
        }

        // The defaults and cursor queries of variables, in the block that declares them.
        let mut scopes = Vec::new();
        for (dno, datum) in function.datums.iter().enumerate() {
            let block = self
                .block_of_dno
                .get(dno)
                .copied()
                .flatten()
                .unwrap_or(root);
            let mut exprs = datum.expressions();
            let cursor_query = match &datum.node {
                Some(Datum::Var(var)) => var.cursor_explicit_expr.as_ref(),
                _ => None,
            };
            if let Some(query) = cursor_query {
                exprs.retain(|expr| !std::ptr::eq(*expr, query));
            }
            scopes.extend(exprs.into_iter().map(|expr| (expr, block, dno)));
            if let Some(query) = cursor_query {
                let label = match &datum.node {
                    Some(Datum::Var(var)) => var.refname.as_str(),
                    _ => "",
                };
                let arguments = cursors
                    .iter()
                    .find(|(cursor, _)| *cursor == dno)
                    .map(|(_, arguments)| arguments.clone())
                    .unwrap_or_default();
                let cursor = self.push_block(Some(block), label, arguments, false);
                scopes.push((query, cursor, dno));
            }
        }
        // Statement expressions after those of the datums, like `PLpgSQLFunction::expressions`.
        scopes.extend(statements);
        scopes
    }

    /// Adds the block of names of `n` under `parent`, and that of its exception section, which
    /// also has `SQLSTATE` and `SQLERRM`. Returns both.
    fn push_block_of(
        &mut self,
        parent: usize,
        n: &pgls_query::protobuf::PLpgSqlStmtBlock,
        cursor_arguments: &[usize],
    ) -> (usize, usize) {
        let declared = n
            .initvarnos
            .iter()
            .filter_map(|&dno| Self::dno(dno))
            .filter(|dno| !cursor_arguments.contains(dno));
        let body = self.push_block(Some(parent), &n.label, declared, false);
        let handlers = match &n.exceptions {
            Some(exceptions) => {
                let special = [exceptions.sqlstate_varno, exceptions.sqlerrm_varno];
                self.set_kind(&special, PlpgsqlVariableKind::Special);
                self.push_block(
                    Some(body),
                    "",
                    special.into_iter().filter_map(Self::dno),
                    true,
                )
            }
            None => body,
        };
        (body, handlers)
    }

    /// Pushes the statements of a body and of its exception handlers onto the walk's stack, so
    /// that they are popped in source order.
    fn push_children(
        &self,
        stack: &mut Vec<(&'f PLpgSqlStmt, usize)>,
        body: impl DoubleEndedIterator<Item = &'f PLpgSqlStmt>,
        body_block: usize,
        handlers: impl DoubleEndedIterator<Item = &'f pgls_query::protobuf::PLpgSqlException>,
        handler_block: usize,
    ) {
        stack.extend(
            handlers
                .flat_map(|handler| &handler.action)
                .rev()
                .map(|stmt| (stmt, handler_block)),
        );
        stack.extend(body.rev().map(|stmt| (stmt, body_block)));
    }

    /// The names that the `name ALIAS FOR ...` declarations of `split`, the split of `body`,
    /// declare ([`decl_aliasitem`]).
    ///
    /// [`decl_aliasitem`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L618
    fn aliases(split: &PlpgsqlSplit, body: &str) -> Vec<PlpgsqlAlias> {
        split
            .declarations
            .iter()
            .filter(|declaration| declaration.kind == PlpgsqlDeclarationKind::Alias)
            .filter_map(|declaration| {
                let name = body.get(std::ops::Range::<usize>::from(declaration.name))?;
                // The last token of the target is its last name or the parameter.
                let target = declaration.alias_for.and_then(|target| {
                    let tokens = split.tokens.get(split.token_index(target.start())..)?;
                    let last = tokens
                        .iter()
                        .take_while(|token| token.range.end() <= target.end())
                        .last()?;
                    let text = body.get(std::ops::Range::<usize>::from(last.range))?;
                    if last.is_word() {
                        Some(Identifier::new(text).name())
                    } else {
                        text.starts_with('$').then(|| text.to_owned())
                    }
                });
                Some(PlpgsqlAlias {
                    name: Identifier::new(name).name(),
                    target,
                })
            })
            .collect()
    }

    /// Whether the body `body`, split into `split`, has a `#variable_conflict` option: an option
    /// piece whose first word is its name ([`comp_options`]). The options come before the
    /// body's block.
    ///
    /// [`comp_options`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L374
    fn sets_variable_conflict(split: &PlpgsqlSplit, body: &str) -> bool {
        split
            .pieces
            .iter()
            .take_while(|piece| piece.kind == PlpgsqlPieceKind::Option)
            .any(|piece| {
                let tokens = split
                    .tokens
                    .get(split.token_index(piece.range.start())..)
                    .unwrap_or_default();
                tokens
                    .iter()
                    .take_while(|token| token.range.end() <= piece.range.end())
                    .find(|token| token.is_word())
                    .and_then(|token| body.get(std::ops::Range::<usize>::from(token.range)))
                    .is_some_and(|name| name.eq_ignore_ascii_case("variable_conflict"))
            })
    }
}

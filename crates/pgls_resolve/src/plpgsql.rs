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

use pgls_catalog::typing::{
    Decision, Type, TypeId, lookup_rowtype_domain, normalize_type_name, type_is_rowtype,
};
use pgls_catalog::{Behavior, Catalog, ColumnInfo, TypeInfo, TypeKind};
use pgls_query::protobuf::{
    CreateFunctionStmt, PLpgSqlExpr, PLpgSqlFunction, PLpgSqlPromiseType, PLpgSqlResolveOption,
    PLpgSqlStmt, PLpgSqlStmtBlock, PLpgSqlTrigtype, PLpgSqlTypeType, PLpgSqlVar, TypeName,
    p_lpg_sql_datum::Node as Datum, p_lpg_sql_stmt::Node as Stmt,
};
use pgls_query::{CASE_VARIABLE_PREFIX, Identifier, NodeEnum, QualifiedName};
use pgls_query_ext::{
    function_body::{EmbeddedKind, EmbeddedStatement},
    plpgsql_body::{DeclaredVariable, PlpgsqlBody, StatementLocation, VariableLocation},
};
use pgls_statement_splitter::plpgsql::{
    PlpgsqlDeclaration, PlpgsqlDeclarationKind, PlpgsqlPieceKind, PlpgsqlSplit,
    PlpgsqlStatementKind,
};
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
    /// records, `NEW` and `OLD`, `%TYPE` and `%ROWTYPE`, and any type outside `pg_catalog`, which
    /// libpg_query reads as `record` because it has no catalog. In a body that doesn't compile,
    /// the type as written.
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
    /// composite type: the type, like `users`, the relation of `%ROWTYPE`, like `users` of
    /// `users%rowtype`, or that of the variable or parameter `x` of `x%TYPE`, see
    /// [`PlpgsqlNames::scope_type_copies`]. Parsed once, where the variable is declared. `None`
    /// for the types that are no composite type, like those of [`Self::type_name`] or `record`,
    /// and arrays. See [`Self::row_type`].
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
    /// The `TG_` variables have the fixed types that PL/pgSQL declares them with
    /// ([`plpgsql_compile_callback`]), like `text` for `TG_OP` and `_text` for `TG_ARGV`, and
    /// only get their values when the function reads them ([`plpgsql_fulfill_promise`]).
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L506
    /// [`plpgsql_fulfill_promise`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L1384
    fn of_var(dno: usize, var: &PLpgSqlVar) -> Self {
        // A type libpg_query couldn't resolve has no OID, like `users%rowtype` or `x%type`.
        let type_name = var.datatype.as_ref().and_then(|datatype| {
            (datatype.typoid != 0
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
        info.id.clone().map(Type::Named)
    }

    /// The composite type of the variable, if the declaration names one that the catalog
    /// knows: a composite type, like `v users`, the row type of a relation, like
    /// `v users%rowtype` ([`plpgsql_parse_wordrowtype`]), or a domain over a composite type,
    /// whose fields are those of the composite type ([`build_datatype`]). PL/pgSQL compiles
    /// these as a record of that type. `None` for `record`, `NEW` and `OLD`, and any other type.
    ///
    /// Cost: a type lookup of [`Self::row_type_name`], and one per domain.
    ///
    /// [`plpgsql_parse_wordrowtype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1667
    /// [`build_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1974
    pub(crate) fn row_type(&self, catalog: &Catalog, search_path: &[String]) -> Option<TypeInfo> {
        let info = self.named_type(catalog, search_path)?;
        lookup_rowtype_domain(catalog, info)
            .filter(|info| info.kind == Some(TypeKind::Composite))
            .map(Arc::unwrap_or_clone)
    }

    /// The type that [`Self::row_type_name`] names, if the catalog knows it.
    ///
    /// Cost: a type lookup.
    fn named_type(&self, catalog: &Catalog, search_path: &[String]) -> Option<Arc<TypeInfo>> {
        let (schema, name) = self.row_type_name.as_ref()?;
        catalog.type_(schema.as_deref(), name, search_path).found()
    }

    /// Whether the variable's type is certainly not a row, so that PL/pgSQL compiles it as a
    /// scalar ([`build_datatype`]): a type of [`Self::type_name`], or one outside `pg_catalog`
    /// whose kind the catalog knows, like a domain over a scalar, an enum or a range, which
    /// libpg_query compiles as a record. Not a type the catalog doesn't know.
    ///
    /// Cost: a type lookup, and one per domain.
    ///
    /// [`build_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1974
    pub(crate) fn is_scalar_in(&self, catalog: &Catalog, search_path: &[String]) -> bool {
        let ty = self.type_in(catalog, search_path).or_else(|| {
            self.named_type(catalog, search_path)?
                .id
                .clone()
                .map(Type::Named)
        });
        ty.is_some_and(|ty| type_is_rowtype(catalog, &ty) == Decision::Known(false))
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
    /// Where each parameter of [`FunctionContext::params`] is declared by its name in the
    /// signature, see [`PlpgsqlBody::parameter_names`]. Empty for a `DO` block.
    parameters: Vec<Option<TextRange>>,
    /// The blocks of names: of the function, of each block, loop over a variable it declares,
    /// exception section, and of the arguments of cursors. Each block's parent comes before it.
    blocks: Vec<Block>,
    /// The labels of the blocks and loops in source order, the function's first, and then those
    /// of the cursors, see [`PlpgsqlLabelKind`].
    pub labels: Vec<PlpgsqlLabel>,
    /// The names that `ALIAS FOR` declarations give to variables, which libpg_query's tree
    /// doesn't keep. `None` without the body's text, so that any name may be one.
    aliases: Option<Vec<PlpgsqlAlias>>,
    /// The names that the statements of the body name without an expression for them, like
    /// `x := ...`, `INTO x`, `RETURN x` and `EXIT label`, and the name and target of each
    /// `ALIAS FOR` declaration whose target is certain, as references in the statement that
    /// creates the function, see [`Self::targets`]. Without the statements' locations, only those
    /// of the aliases.
    targets: Vec<Reference>,
    /// The variables declared `x%TYPE`, by their index in [`Self::variables`], in that order,
    /// with the variable or parameter that `x` names, see [`Self::scope_type_copies`].
    type_copies: Vec<(usize, PlpgsqlName)>,
    /// What the body's `#variable_conflict` option sets, if it has one. Otherwise the
    /// `plpgsql.variable_conflict` setting applies.
    pub variable_conflict: Option<VariableConflict>,
    /// Whether the function is a trigger function for `INSERT`, `UPDATE` and `DELETE`.
    pub dml_trigger: bool,
    /// The names of the table of the triggers of a trigger function for `INSERT`, `UPDATE` and
    /// `DELETE` that plpgsql_check's in-comment option `relid` gives, like `public.users` of
    /// `-- @plpgsql_check_options: relid = public.users`, see [`PlpgsqlBody::plpgsql_check_relid`].
    pub relid: Option<Vec<String>>,
}

/// A `name ALIAS FOR target` declaration ([`decl_aliasitem`]). PL/pgSQL adds the name to the
/// names of its block, for the variable or parameter that the target names where the alias is
/// declared, so the name means that one after the declaration, in the block and the blocks in
/// it.
///
/// [`decl_aliasitem`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L655
#[derive(Debug, PartialEq, Eq)]
pub struct PlpgsqlAlias {
    pub name: String,
    /// The names of the target as written, like `outer` and `x` of `outer.x`, up to three, or a
    /// parameter `$n`. `None` if the declaration has no target, or more names.
    target: Option<Vec<String>>,
    /// Where the name is declared in the statement that creates the function. `None` if the
    /// alias wasn't located.
    pub declaration: Option<TextRange>,
    /// Where the alias is declared, and what it names. `None` if its block isn't known, so that
    /// the name may be the alias anywhere in the body.
    scope: Option<AliasScope>,
}

/// The `<<label>>` of a block or loop ([`opt_block_label`], [`opt_loop_label`]). PL/pgSQL adds
/// it to the names of the block or loop, where `EXIT label` and `CONTINUE label` name the
/// innermost block or loop around them with the label ([`plpgsql_ns_lookup_label`]), and
/// `label.x` the variable `x` of it ([`plpgsql_ns_lookup`]). There is one per labelled block or
/// loop of the tree, so two blocks with the same label have two labels. The function's name and
/// the name of a cursor are labels too, see [`PlpgsqlLabelKind`].
///
/// [`opt_block_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2448
/// [`opt_loop_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2460
/// [`plpgsql_ns_lookup_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L195
/// [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
#[derive(Debug, PartialEq, Eq)]
pub struct PlpgsqlLabel {
    pub name: String,
    pub kind: PlpgsqlLabelKind,
    /// The line of the block or loop, see [`PlpgsqlVariable::lineno`]; a block is on the line
    /// of its `BEGIN`. `0` for the function's label, and that of the cursor for a cursor's.
    pub lineno: i32,
    /// Where `<<label>>` declares the name in the statement that creates the function, and the
    /// function's name in its signature for its label. `None` if the statements of the body
    /// weren't located, see [`PlpgsqlNames::of`], and for the label of a cursor, whose name the
    /// cursor declares.
    pub declaration: Option<TextRange>,
}

/// What a [`PlpgsqlLabel`] labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlLabelKind {
    Block,
    Loop,
    /// The function's own block, the outermost names of the body, whose label is the
    /// function's name ([`plpgsql_compile_callback`]), like `f` of `f.x`.
    ///
    /// [`plpgsql_compile_callback`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L271
    Function,
    /// The arguments of a cursor in its query, whose label is the cursor's name
    /// ([`decl_statement`]), like `c` of `c.arg`. The cursor, by its index in
    /// [`PlpgsqlNames::variables`].
    ///
    /// [`decl_statement`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L554
    Cursor(usize),
}

/// What a name in a PL/pgSQL function names, see [`FunctionContext::plpgsql_symbol`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlpgsqlSymbol {
    /// A parameter or variable, by its `dno`. The parameters are the first datums.
    Datum(usize),
    /// A label, by its index in [`PlpgsqlNames::labels`].
    Label(usize),
}

/// Where an [`PlpgsqlAlias`] is declared among the names of the function.
#[derive(Debug, PartialEq, Eq)]
struct AliasScope {
    /// The block whose `DECLARE` section declares the alias.
    block: usize,
    /// The `dno` of the variable that the section declares last before the alias, if any. An
    /// expression sees the alias where it sees the variables declared after it.
    after: Option<usize>,
    /// What the alias names: a variable or parameter. `None` if the target isn't certain.
    target: Option<PlpgsqlName>,
}

impl AliasScope {
    /// Whether the alias is declared before an expression that sees the variables whose `dno`
    /// is below `declared_before`.
    fn declared_before(&self, declared_before: usize) -> bool {
        self.after.is_none_or(|after| after < declared_before)
    }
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
    /// of its expressions, see [`FunctionContext::plpgsql`], whose `locations` it takes.
    /// `statements` are where [`PlpgsqlBody::locate`] found the statements of the body, for
    /// [`Self::targets`]; empty if they aren't needed. `None` if `stmt` is no `CREATE FUNCTION`,
    /// `CREATE PROCEDURE` or `DO`, the body doesn't compile, or a parameter can't be read.
    pub fn of<'f>(
        stmt: &NodeEnum,
        body: &'f PlpgsqlBody,
        locations: &[VariableLocation<'_>],
        statements: &[StatementLocation<'_>],
    ) -> Option<PlpgsqlScopes<'f>> {
        let function = body.function()?;
        let (function_name, params, volatility) = FunctionContext::plpgsql_signature(stmt)?;
        let (names, scopes) = PlpgsqlNamesBuilder::build(
            function,
            &function_name,
            &params,
            body,
            locations,
            statements,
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
                        dynamic_params: Vec::new(),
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
    /// with the variable or alias of the same name of an enclosing block declared before it that
    /// it shadows, the innermost one, if there is one: a variable the body declares, one that
    /// PL/pgSQL declares, like `FOUND` or the `SQLERRM` of an exception handler, or an
    /// `ALIAS FOR` name. Postgres warns about them with
    /// `plpgsql.extra_warnings = 'shadowed_variables'` ([`decl_varname`]), whose lookup finds
    /// aliases too ([`plpgsql_ns_lookup`]). Parameters are not variables here, see
    /// [`FunctionContext::params`].
    ///
    /// Cost: O(variables × depth of the blocks × aliases).
    ///
    /// [`decl_varname`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L713
    /// [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
    pub fn declared_variables(&self) -> Vec<(&PlpgsqlVariable, Option<PlpgsqlShadowed<'_>>)> {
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
                let shadowed = self.enclosing(index).skip(1).find_map(|(outer, _)| {
                    if let Some(&shadowed) = by_name.get(&(outer, declared.name.as_str())) {
                        return Some(self.variables.get(shadowed).map(PlpgsqlShadowed::Variable));
                    }
                    self.aliases
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .find(|alias| {
                            alias.name == declared.name
                                && alias
                                    .scope
                                    .as_ref()
                                    .is_some_and(|scope| scope.block == outer)
                        })
                        .map(|alias| Some(PlpgsqlShadowed::Alias(alias)))
                });
                // The arguments of a cursor see only the names of its block declared before
                // them.
                let shadowed = shadowed.flatten().filter(|shadowed| match shadowed {
                    PlpgsqlShadowed::Variable(shadowed) => shadowed.dno < declared.dno,
                    PlpgsqlShadowed::Alias(alias) => alias
                        .scope
                        .as_ref()
                        .is_some_and(|scope| scope.declared_before(declared.dno)),
                });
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

    /// The variable named `name` in `block` whose `dno` is below `declared_before`.
    ///
    /// Cost: [`Block::named`].
    fn variable_in(&self, block: &Block, name: &str, declared_before: usize) -> Option<usize> {
        block.named(&self.variables, name).find(|&index| {
            self.variables
                .get(index)
                .is_some_and(|variable| variable.dno < declared_before)
        })
    }

    /// What the unqualified `name` means in the block at `block`, where the variables whose
    /// `dno` is below `declared_before` are declared: in the innermost block that declares the
    /// name, its variable, or the variable or parameter that its alias names ([`plpgsql_ns_lookup`]).
    /// Otherwise the name may be an alias whose block isn't known, and any name may be one
    /// without the body's text.
    ///
    /// Cost: O(blocks around `block` × (log variables of a block + aliases)).
    ///
    /// [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
    fn lookup_at(&self, block: usize, declared_before: usize, name: &str) -> Option<PlpgsqlName> {
        let aliases = self.aliases.as_deref().unwrap_or_default();
        for (index, names) in self.enclosing(block) {
            if let Some(variable) = self.variable_in(names, name, declared_before) {
                return Some(PlpgsqlName::Variable(variable));
            }
            let alias = aliases.iter().find_map(|alias| {
                let scope = alias.scope.as_ref()?;
                (alias.name == name
                    && scope.block == index
                    && scope.declared_before(declared_before))
                .then_some(scope)
            });
            if let Some(scope) = alias {
                return Some(scope.target.unwrap_or(PlpgsqlName::Alias));
            }
        }
        self.aliases
            .as_ref()
            .is_none_or(|aliases| {
                aliases
                    .iter()
                    .any(|alias| alias.scope.is_none() && alias.name == name)
            })
            .then_some(PlpgsqlName::Alias)
    }

    /// What the qualified name `names`, of two or three names, means in the block at `block`, where
    /// the variables whose `dno` is below `declared_before` are declared, with the block whose
    /// label is the first name if it takes two names. Port of [`plpgsql_ns_lookup`]: in each block
    /// from the innermost out, the first name as a variable, alias or, in the function's own block,
    /// parameter, unless it is a scalar variable of a type that libpg_query knows, or with
    /// `catalog`, that the catalog knows, see [`PlpgsqlVariable::is_scalar_in`], taking one name.
    /// Then, if the block's label is the first name, the second name in the block, unless it is a
    /// scalar variable and there is a third name, taking two. `params` are the function's
    /// parameters, whose types aren't known here, so a parameter matches like a record.
    /// [`PlpgsqlName::Alias`] if an alias whose target or block isn't known may be the name, like
    /// [`Self::lookup_at`].
    ///
    /// Cost: O(depth of the blocks × (log variables of a block + aliases + parameters)), and with
    /// `catalog` a type lookup per variable of the name whose type libpg_query doesn't know.
    ///
    /// [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
    fn lookup_qualified_at(
        &self,
        block: usize,
        declared_before: usize,
        names: &[&str],
        params: &[FunctionParam],
        catalog: Option<(&Catalog, &[String])>,
    ) -> Option<(PlpgsqlName, Option<usize>)> {
        let [first, second, ..] = names else {
            return None;
        };
        let aliases = self.aliases.as_deref().unwrap_or_default();
        // The item named `name` in the block at `index`, if it may be qualified with a name
        // after it, when `qualified`.
        let item = |index: usize, names: &Block, name: &str, qualified: bool| {
            let is_row = |found: PlpgsqlName| match found {
                // A variable whose type libpg_query doesn't know may be a record.
                PlpgsqlName::Variable(variable) => {
                    !qualified
                        || self.variables.get(variable).is_some_and(|variable| {
                            (variable.record || variable.type_name.is_none())
                                && !catalog.is_some_and(|(catalog, search_path)| {
                                    variable.is_scalar_in(catalog, search_path)
                                })
                        })
                }
                PlpgsqlName::Param(_) | PlpgsqlName::Alias => true,
            };
            if let Some(variable) = self.variable_in(names, name, declared_before) {
                return Some(PlpgsqlName::Variable(variable)).filter(|&found| is_row(found));
            }
            let alias = aliases.iter().find_map(|alias| {
                let scope = alias.scope.as_ref()?;
                (alias.name == name
                    && scope.block == index
                    && scope.declared_before(declared_before))
                .then_some(scope.target.unwrap_or(PlpgsqlName::Alias))
            });
            if let Some(found) = alias {
                return Some(found).filter(|&found| is_row(found));
            }
            // The function's own block, whose label is its name, has its parameters.
            names
                .parent
                .is_none()
                .then(|| {
                    params
                        .iter()
                        .position(|param| param.name.as_deref() == Some(name))
                })
                .flatten()
                .map(PlpgsqlName::Param)
        };
        for (index, names_of_block) in self.enclosing(block) {
            if let Some(found) = item(index, names_of_block, first, true) {
                return Some((found, None));
            }
            if names_of_block.label.as_deref() == Some(*first)
                && let Some(found) = item(index, names_of_block, second, names.len() > 2)
            {
                return Some((found, Some(index)));
            }
        }
        self.aliases
            .as_ref()
            .is_none_or(|aliases| {
                aliases.iter().any(|alias| {
                    alias.scope.is_none() && (alias.name == *first || alias.name == *second)
                })
            })
            .then_some((PlpgsqlName::Alias, None))
    }

    /// Puts the alias at each index in its block, `declared` at the index (see
    /// [`PlpgsqlNamesBuilder::alias_scopes`]), with what it names, in source order, and where
    /// `body` declares it. `params` are the function's parameters.
    fn scope_aliases(
        &mut self,
        declared: Vec<Option<(usize, Option<usize>)>>,
        body: &PlpgsqlBody,
        params: &[FunctionParam],
    ) {
        let declarations = body
            .split()
            .declarations
            .iter()
            .filter(|declaration| declaration.kind == PlpgsqlDeclarationKind::Alias);
        for (index, (declaration, declared)) in declarations.zip(declared).enumerate() {
            // Each alias sees the ones before it, which already have their scope.
            let target =
                declared.and_then(|(block, after)| self.alias_target(index, block, after, params));
            let scope = declared.map(|(block, after)| AliasScope {
                block,
                after,
                target: target.map(|(found, _)| found),
            });
            let name = body.to_statement(declaration.name);
            let Some(alias) = self
                .aliases
                .as_mut()
                .and_then(|aliases| aliases.get_mut(index))
            else {
                continue;
            };
            // The name of the alias and its target, if the target names a variable or parameter
            // with all of its names, or a record with all but the last, a field, which PL/pgSQL
            // reads and leaves out: the alias of `r.f` is one of the record `r`
            // ([`decl_aliasitem`]).
            //
            // [`decl_aliasitem`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L685
            let written = alias.target.as_ref().map_or(0, Vec::len);
            let taken = |label: Option<usize>| 1 + usize::from(label.is_some());
            if let Some((found, label)) = target
                .filter(|&(_, label)| matches!(written.checked_sub(taken(label)), Some(0 | 1)))
            {
                let mut target = declaration
                    .alias_for
                    .map(|target| body.to_statement(target));
                // The field of `r.f`, and `r` without it.
                if taken(label) < written {
                    let parts = target.map(|target| body.name_parts(target));
                    let (record, field) = match parts.as_deref() {
                        Some([first, .., record, field]) => {
                            (Some(first.1.cover(record.1)), Some(field))
                        }
                        Some([record, field]) => (Some(record.1), Some(field)),
                        _ => (None, None),
                    };
                    target = record;
                    let dno = match found {
                        PlpgsqlName::Variable(index) => self.variables.get(index).map(|v| v.dno),
                        PlpgsqlName::Param(index) => Some(index),
                        PlpgsqlName::Alias => None,
                    };
                    if let (Some(record), Some((name, span))) = (dno, field) {
                        self.targets
                            .extend(i32::try_from(u32::from(span.start())).ok().map(|location| {
                                Reference::Field {
                                    location,
                                    span: Some(*span),
                                    record,
                                    name: name.clone(),
                                }
                            }));
                    }
                }
                self.targets.extend(
                    [Some(name), target]
                        .into_iter()
                        .flatten()
                        .filter_map(|span| found.reference(span)),
                );
                // The label of `label.x`.
                let label = label.and_then(|block| self.blocks.get(block)?.declared_label);
                let first = target.and_then(|target| Some(body.name_parts(target).first()?.1));
                if let (Some(label), Some(span)) = (label, first) {
                    self.targets
                        .extend(PlpgsqlNamesBuilder::label_reference(label, span));
                }
            }
            alias.declaration = Some(name);
            alias.scope = scope;
        }
    }

    /// What the target of the alias at `index`, declared in the block `block` after the
    /// variable `after` of its section, names where it is declared ([`decl_aliasitem`]): a
    /// variable or alias in scope there, a parameter by its name or as `$n`, or for a qualified
    /// target what [`Self::lookup_qualified_at`] finds, like a variable of a block by its label,
    /// a parameter by the function's name, or the record of `label.record.field`, whatever
    /// names it takes, with the block whose label is the first name if it takes two, see
    /// [`Self::lookup_qualified_at`]. `None` if it isn't certain.
    ///
    /// [`decl_aliasitem`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L655
    fn alias_target(
        &self,
        index: usize,
        block: usize,
        after: Option<usize>,
        params: &[FunctionParam],
    ) -> Option<(PlpgsqlName, Option<usize>)> {
        let target = self.aliases.as_ref()?.get(index)?.target.as_deref()?;
        if let [name] = target
            && let Some(number) = name.strip_prefix('$')
        {
            let param = number.parse::<usize>().ok()?.checked_sub(1)?;
            return (param < params.len()).then_some((PlpgsqlName::Param(param), None));
        }
        // The variables of the blocks around come before those of the alias's section.
        let declared_before = match after {
            Some(after) => after + 1,
            None => self
                .blocks
                .get(block)?
                .variables
                .iter()
                .filter_map(|&variable| Some(self.variables.get(variable)?.dno))
                .min()
                .unwrap_or(usize::MAX),
        };
        let names: Vec<&str> = target.iter().map(String::as_str).collect();
        let found = match names.as_slice() {
            [name] => self
                .lookup_at(block, declared_before, name)
                .or_else(|| {
                    params
                        .iter()
                        .position(|param| param.name.as_deref() == Some(*name))
                        .map(PlpgsqlName::Param)
                })
                .map(|found| (found, None)),
            names => self.lookup_qualified_at(block, declared_before, names, params, None),
        };
        found.filter(|&(found, _)| found != PlpgsqlName::Alias)
    }

    /// The `ALIAS FOR` declarations of the body, in source order. Each comes with the variable
    /// or alias of the same name of an enclosing block that it shadows, the innermost one, if its
    /// block is known and there is one, like [`Self::declared_variables`].
    ///
    /// Cost: O(aliases × (variables of the blocks around them + aliases)).
    pub fn declared_aliases(&self) -> Vec<(&PlpgsqlAlias, Option<PlpgsqlShadowed<'_>>)> {
        let aliases = self.aliases.as_deref().unwrap_or_default();
        aliases
            .iter()
            .map(|alias| {
                let shadowed = alias.scope.as_ref().and_then(|scope| {
                    self.enclosing(scope.block)
                        .skip(1)
                        .find_map(|(index, block)| {
                            if let Some(variable) = self.variable_in(block, &alias.name, usize::MAX)
                            {
                                return self.variables.get(variable).map(PlpgsqlShadowed::Variable);
                            }
                            aliases
                                .iter()
                                .find(|outer| {
                                    outer.name == alias.name
                                        && outer
                                            .scope
                                            .as_ref()
                                            .is_some_and(|outer| outer.block == index)
                                })
                                .map(PlpgsqlShadowed::Alias)
                        })
                });
                (alias, shadowed)
            })
            .collect()
    }
}

/// What a declaration of a PL/pgSQL function shadows, see [`PlpgsqlNames::declared_aliases`].
#[derive(Debug, Clone, Copy)]
pub enum PlpgsqlShadowed<'a> {
    Variable(&'a PlpgsqlVariable),
    Alias(&'a PlpgsqlAlias),
}

impl PlpgsqlNames {
    /// Gives each variable declared `x%TYPE` the row type of `x`, the variable or parameter that
    /// the name means where it is declared, so that a copy of a row variable has its fields, and
    /// records it in [`Self::type_copies`]. `x` is looked up like [`plpgsql_parse_wordtype`] does,
    /// and `a.b` like [`plpgsql_parse_cwordtype`]: a variable or parameter qualified with the
    /// label of its block or the function's name, else a column of the table `a`, which keeps no
    /// row type, as do three names. Runs after [`Self::scope_aliases`], since `x` may be an alias.
    /// `params` are the function's parameters. Returns the variables declared `label.x%TYPE`, by
    /// their index in [`Self::variables`], with the label, by its index in [`Self::labels`].
    ///
    /// Cost: O(variables × variables of the blocks around them × aliases), once per function.
    ///
    /// [`plpgsql_parse_wordtype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1514
    /// [`plpgsql_parse_cwordtype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1555
    fn scope_type_copies(&mut self, params: &[FunctionParam]) -> Vec<(usize, usize)> {
        let mut labelled = Vec::new();
        let mut block_of = vec![None; self.variables.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for &variable in &block.variables {
                if let Some(slot) = block_of.get_mut(variable) {
                    *slot = Some(index);
                }
            }
        }
        // Variables are in the order of their declaration, so `x` has its row type already.
        for (index, block) in block_of.into_iter().enumerate() {
            let Some(variable) = self.variables.get(index) else {
                continue;
            };
            let Some(word) = variable
                .declared_type
                .as_deref()
                .and_then(|declared| declared.rsplit_once('%'))
                .filter(|(_, suffix)| suffix.trim().eq_ignore_ascii_case("type"))
                .map(|(word, _)| word.trim())
                .filter(|word| !word.is_empty())
            else {
                continue;
            };
            let names = Identifier::split_names(word).unwrap_or_default();
            let copied = match names.as_slice() {
                [word] => block
                    .and_then(|block| self.lookup_at(block, variable.dno, word))
                    .or_else(|| {
                        params
                            .iter()
                            .position(|param| param.name.as_deref() == Some(word.as_str()))
                            .map(PlpgsqlName::Param)
                    }),
                // `label.x` or `function.param`, unless it is a column `table.column`.
                [first, second] => block
                    .and_then(|block| {
                        let names = [first.as_str(), second.as_str()];
                        self.lookup_qualified_at(block, variable.dno, &names, params, None)
                    })
                    .and_then(|(found, label)| {
                        let declared = self.blocks.get(label?)?.declared_label;
                        labelled.extend(declared.map(|declared| (index, declared)));
                        Some(found)
                    }),
                _ => None,
            };
            let copied = copied.filter(|&copied| copied != PlpgsqlName::Alias);
            let row_type_name = match copied {
                Some(PlpgsqlName::Variable(of)) => self
                    .variables
                    .get(of)
                    .and_then(|of| of.row_type_name.clone()),
                Some(PlpgsqlName::Param(of)) => params
                    .get(of)
                    .filter(|param| !param.is_array)
                    .map(|param| (param.type_schema.clone(), param.type_name.clone())),
                Some(PlpgsqlName::Alias) | None => None,
            };
            if let Some(copied) = copied {
                self.type_copies.push((index, copied));
            }
            if let Some(variable) = self.variables.get_mut(index) {
                variable.row_type_name = row_type_name;
            }
        }
        labelled
    }

    /// The names of the parameters, variables and labels where they are declared, as references
    /// to them, in the statement that creates the function, see
    /// [`PlpgsqlBody::parameter_names`], [`PlpgsqlVariable::declaration`] and
    /// [`PlpgsqlLabel::declaration`].
    pub fn declarations(&self) -> impl Iterator<Item = Reference> + '_ {
        let parameters = self
            .parameters
            .iter()
            .enumerate()
            .filter_map(|(index, span)| {
                let span = (*span)?;
                Some(Reference::Parameter {
                    location: i32::try_from(u32::from(span.start())).ok()?,
                    span: Some(span),
                    index,
                })
            });
        let variables = self
            .variables
            .iter()
            .enumerate()
            .filter_map(|(index, variable)| {
                let span = variable.declaration?;
                Some(Reference::Variable {
                    location: i32::try_from(u32::from(span.start())).ok()?,
                    span: Some(span),
                    index,
                })
            });
        // The function's name in its signature isn't the body's.
        let labels = self.labels.iter().enumerate().filter_map(|(index, label)| {
            let span = label
                .declaration
                .filter(|_| label.kind != PlpgsqlLabelKind::Function)?;
            Some(Reference::Label {
                location: i32::try_from(u32::from(span.start())).ok()?,
                span: Some(span),
                index,
            })
        });
        parameters.chain(variables).chain(labels)
    }

    /// The names that the statements of the body name without an expression for them, as
    /// references to the parameters, variables and labels in the statement that creates the
    /// function, like the targets of `x := ...` and `INTO x`, `x` of `RETURN x` and the cursor `c`
    /// of `FETCH c`, see [`PlpgsqlBody::named_variables`], and the named arguments of a cursor,
    /// like `p` of `OPEN c(p := 1)`. The record of a field, like `r` of `r.f := ...`, and the
    /// variable that an alias names are the datums that PL/pgSQL keeps, and the field has a
    /// [`Reference::Field`]. A qualified target, like `outer.x := ...`, has a reference to its
    /// label too, and so have `EXIT label`, `CONTINUE label` and `END label`, see
    /// [`PlpgsqlBody::label_names`], and `outer.x%TYPE`. The name and target of an `ALIAS FOR`
    /// declaration, like `a` and `$1` of `a alias for $1`, reference the variable or parameter
    /// that the target names, if it is certain, also the record of `a alias for r.f`, and a
    /// qualified target its label. In source order.
    pub fn targets(&self) -> &[Reference] {
        &self.targets
    }

    /// The label that the `EXIT` or `CONTINUE` of a statement in the block at `block` names: of
    /// the innermost block or loop around it with the label `name` ([`plpgsql_ns_lookup_label`]),
    /// or the function's own block, whose label is its name.
    ///
    /// [`plpgsql_ns_lookup_label`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L195
    fn label_at(&self, block: usize, name: &str) -> Option<usize> {
        self.enclosing(block)
            .find(|(_, names)| names.label.as_deref() == Some(name))?
            .1
            .declared_label
    }
}

/// The names of a block, loop or exception section.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    parent: Option<usize>,
    label: Option<String>,
    /// The `<<label>>` of the block or loop, by its index in [`PlpgsqlNames::labels`]. `None`
    /// for the function's own block, whose label is its name, and the block of the arguments of
    /// a cursor, whose label is the cursor's name.
    declared_label: Option<usize>,
    /// Indices into [`PlpgsqlNames::variables`].
    variables: Vec<usize>,
    /// `variables` sorted by name, those of a name in the order of `variables`, see
    /// [`Self::named`].
    by_name: Vec<usize>,
    /// Whether PL/pgSQL declares the variables itself: those of the function, like `FOUND`, of
    /// an exception section and of a `CASE` with a test expression. The others are declared by
    /// the body, in a block, as the variable of a loop or as the arguments of a cursor.
    implicit: bool,
}

impl Block {
    /// A block of names whose variables are `variables`, indices into `all`, the variables of
    /// the function, in the order they are declared.
    ///
    /// Cost: O(variables × log variables).
    fn new(
        parent: Option<usize>,
        label: Option<String>,
        variables: Vec<usize>,
        implicit: bool,
        all: &[PlpgsqlVariable],
    ) -> Self {
        let mut by_name = variables.clone();
        by_name.sort_by_key(|&index| all.get(index).map(|variable| variable.name.as_str()));
        Self {
            parent,
            label,
            declared_label: None,
            variables,
            by_name,
            implicit,
        }
    }

    /// The variables of the block named `name`, as indices into `all`, the variables of the
    /// function, in the order they are declared.
    ///
    /// Cost: O(log variables of the block + variables named `name`).
    fn named<'s>(
        &'s self,
        all: &'s [PlpgsqlVariable],
        name: &'s str,
    ) -> impl Iterator<Item = usize> + 's {
        let name_of = |index: usize| all.get(index).map(|variable| variable.name.as_str());
        let start = self
            .by_name
            .partition_point(|&index| name_of(index) < Some(name));
        self.by_name
            .get(start..)
            .unwrap_or_default()
            .iter()
            .copied()
            .take_while(move |&index| name_of(index) == Some(name))
    }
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
    /// The row of `NEW` and `OLD`, if the caller knows the table of the triggers that run the
    /// function, see [`FunctionContext::with_trigger_row`].
    trigger_row: Option<Arc<TypeInfo>>,
    /// The values that dynamic SQL reads as `$1`, `$2` and so on, see
    /// [`FunctionContext::dynamic_sql`]. Empty elsewhere.
    dynamic_params: Vec<DynamicParam>,
}

/// A value of the `USING` clause of a PL/pgSQL statement that runs dynamic SQL, which the SQL
/// reads as `$n`, see [`FunctionContext::dynamic_sql`].
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicParam {
    value: PLpgSqlExpr,
    /// The names in scope at the value.
    context: FunctionContext,
}

// `PLpgSqlExpr` has no floats.
impl Eq for DynamicParam {}

impl DynamicParam {
    /// The type of the `$n` of the value: the type of the value, and `text` for an unknown
    /// literal ([`exec_eval_using_params`]), which the parser gives the parameter
    /// ([`paramlist_param_ref`]). `None` if it isn't certain, or is an anonymous row.
    ///
    /// The value's context has no dynamic parameters, so this resolves one level deep.
    ///
    /// Cost: a parse and a resolution of the value.
    ///
    /// [`exec_eval_using_params`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L8877
    /// [`paramlist_param_ref`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/nodes/params.c#L131
    pub(crate) fn type_in(&self, catalog: &Catalog, search_path: &[String]) -> Option<Type> {
        let statement = self.value.statement()?;
        let output = crate::resolve(crate::ResolveParams {
            stmt: &statement,
            catalog,
            search_path,
            function: Some(&self.context),
            transition_tables: None,
            sql: None,
            collect_references: false,
            collect_lookups: false,
        })
        .output?;
        let [column] = output.columns()?.try_into().ok()?;
        match column.ty? {
            Type::Named(id) => Some(Type::Named(id)),
            Type::UnknownLiteral => catalog.builtin_type("text").map(Type::Named),
            Type::Record(_) => None,
        }
    }
}

/// What a name in a PL/pgSQL expression can mean besides a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlpgsqlName {
    /// The variable at this index of [`PlpgsqlNames::variables`].
    Variable(usize),
    /// The parameter at this index of [`FunctionContext::params`], which an `ALIAS FOR`
    /// declaration names.
    Param(usize),
    /// A name that an `ALIAS FOR` declaration may give to any variable.
    Alias,
}

impl PlpgsqlName {
    /// The reference to the variable or parameter of this name by the name at `span` in the
    /// statement that creates the function. `None` for an alias, whose target isn't known.
    fn reference(self, span: TextRange) -> Option<Reference> {
        let location = i32::try_from(u32::from(span.start())).ok()?;
        let span = Some(span);
        match self {
            Self::Variable(index) => Some(Reference::Variable {
                location,
                span,
                index,
            }),
            Self::Param(index) => Some(Reference::Parameter {
                location,
                span,
                index,
            }),
            Self::Alias => None,
        }
    }
}

impl PlpgsqlScope {
    /// The scope of the dynamic SQL of a PL/pgSQL function, like `select 1` in
    /// `EXECUTE 'select 1'`, which Postgres parses when the statement runs, without the names of
    /// the function ([`exec_dynquery_with_params`]).
    ///
    /// [`exec_dynquery_with_params`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L8959
    fn without_names(dynamic_params: Vec<DynamicParam>) -> Self {
        Self {
            names: Arc::new(PlpgsqlNames {
                variables: Vec::new(),
                parameters: Vec::new(),
                blocks: Vec::new(),
                labels: Vec::new(),
                aliases: Some(Vec::new()),
                targets: Vec::new(),
                type_copies: Vec::new(),
                variable_conflict: None,
                dml_trigger: false,
                relid: None,
            }),
            block: 0,
            declared_before: 0,
            trigger_row: None,
            dynamic_params,
        }
    }

    /// The value that dynamic SQL reads as the parameter at `index`, `$1` at 0, see
    /// [`FunctionContext::dynamic_sql`].
    pub(crate) fn dynamic_param(&self, index: usize) -> Option<&DynamicParam> {
        self.dynamic_params.get(index)
    }

    /// The blocks around the expression, innermost first.
    fn blocks(&self) -> impl Iterator<Item = &Block> {
        self.names.enclosing(self.block).map(|(_, block)| block)
    }

    /// What `name` means as an unqualified name, see [`PlpgsqlNames::lookup_at`]. Parameters
    /// are in the function's outermost block, so a variable shadows them; the caller looks them
    /// up when this returns `None`.
    pub(crate) fn lookup(&self, name: &str) -> Option<PlpgsqlName> {
        self.names.lookup_at(self.block, self.declared_before, name)
    }

    /// The variable that the unqualified `name` certainly means at the expression, also through
    /// an `ALIAS FOR` it. `None` if it means none, like a parameter, or may be an alias of
    /// another one.
    pub fn variable_named(&self, name: &str) -> Option<&PlpgsqlVariable> {
        match self.lookup(name)? {
            PlpgsqlName::Variable(index) => self.variable(index),
            PlpgsqlName::Param(_) | PlpgsqlName::Alias => None,
        }
    }

    /// What the qualified name `names` means at the expression, with how many of the names it
    /// takes, see [`PlpgsqlNames::lookup_qualified_at`]: one for a record, or a parameter, whose
    /// field is the next name, two for `label.name`. `params` are the function's parameters.
    pub(crate) fn lookup_qualified(
        &self,
        names: &[&str],
        params: &[FunctionParam],
        catalog: &Catalog,
        search_path: &[String],
    ) -> Option<(PlpgsqlName, usize)> {
        let (found, label) = self.names.lookup_qualified_at(
            self.block,
            self.declared_before,
            names,
            params,
            Some((catalog, search_path)),
        )?;
        Some((found, if label.is_some() { 2 } else { 1 }))
    }

    /// The label whose block the qualified name `names` takes its first name as, like `outer` of
    /// `outer.total`, see [`Self::lookup_qualified`]. `None` if it takes one name, or the block
    /// has no `<<label>>`, like the function's own block, whose label is its name.
    pub(crate) fn qualifying_label(
        &self,
        names: &[&str],
        params: &[FunctionParam],
        catalog: &Catalog,
        search_path: &[String],
    ) -> Option<usize> {
        let (_, block) = self.names.lookup_qualified_at(
            self.block,
            self.declared_before,
            names,
            params,
            Some((catalog, search_path)),
        )?;
        self.names.blocks.get(block?)?.declared_label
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
        self.variables_of(self.blocks())
    }

    /// The `ALIAS FOR` declarations whose names an unqualified name at the expression can refer
    /// to, in source order, of each name one: those of the blocks around the expression declared
    /// before it that no variable or alias of an inner block hides, and those whose block isn't
    /// known, like in a body that doesn't compile, see [`PlpgsqlNames::lookup_at`].
    ///
    /// Cost: O(aliases × (variables of the enclosing blocks + aliases)).
    pub fn visible_aliases(&self) -> Vec<&PlpgsqlAlias> {
        let mut names = std::collections::HashSet::new();
        self.names
            .aliases
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|alias| {
                let names_target = alias
                    .scope
                    .as_ref()
                    .and_then(|scope| scope.target)
                    .unwrap_or(PlpgsqlName::Alias);
                self.lookup(&alias.name) == Some(names_target) && names.insert(alias.name.as_str())
            })
            .collect()
    }

    /// The variables that `label.name` can refer to at the expression: of the enclosing blocks
    /// and loops with the label `label`, innermost first, of each name the innermost one,
    /// declared before the expression, like [`Self::visible_variables`]. The function's own
    /// block has its name as its label, and `FOUND`, `NEW`, `OLD` and the `TG_` variables;
    /// its parameters are [`FunctionContext::params`]. An inner block with the label doesn't
    /// hide a variable of an outer one, since [`plpgsql_ns_lookup`] looks for the name in each.
    ///
    /// Cost: O(variables of the enclosing blocks).
    ///
    /// [`plpgsql_ns_lookup`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_funcs.c#L130
    pub fn labelled_variables(&self, label: &str) -> Vec<&PlpgsqlVariable> {
        self.variables_of(
            self.blocks()
                .filter(|block| block.label.as_deref() == Some(label)),
        )
    }

    /// The variables of `blocks` declared before the expression, of each name the first one, see
    /// [`Self::visible_variables`].
    fn variables_of<'s>(
        &'s self,
        blocks: impl Iterator<Item = &'s Block>,
    ) -> Vec<&'s PlpgsqlVariable> {
        let mut names = std::collections::HashSet::new();
        blocks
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
            .flat_map(move |block| block.named(&self.names.variables, name))
            .filter_map(|index| self.names.variables.get(index))
            .filter(move |variable| variable.dno < self.declared_before)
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
            return self.trigger_row.as_deref().cloned();
        }
        variable.row_type(catalog, search_path)
    }
}

impl FunctionContext {
    /// The datum that the unqualified `name` certainly means in the PL/pgSQL expression of this
    /// context, by `dno`: the innermost variable of the name, which shadows parameters, or else
    /// the parameter, also through an `ALIAS FOR` it. `None` for a name that may be an alias of
    /// another variable, and for one that names neither.
    pub fn plpgsql_datum_named(&self, name: &str) -> Option<usize> {
        let scope = self.plpgsql.as_ref()?;
        match scope.lookup(name) {
            Some(PlpgsqlName::Variable(index)) => {
                scope.variable(index).map(|variable| variable.dno)
            }
            // The parameters are the first datums.
            Some(PlpgsqlName::Param(index)) => Some(index),
            Some(PlpgsqlName::Alias) => None,
            None => self.param_index(name),
        }
    }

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
        PlpgsqlNames::of(stmt, body, locations, &[]).map(|scopes| scopes.expressions)
    }

    /// The context of the dynamic SQL that `stmt`, a statement of the PL/pgSQL function of
    /// `self`, the context of one of its expressions, runs, like `select $1` in
    /// `EXECUTE 'select $1' USING n`: none of the function's names or parameters, see
    /// [`EmbeddedKind::PlpgsqlDynamicStatement`], and the values of its `USING` clause as `$n`,
    /// see [`DynamicParam`], each with the names in scope at it, `context_of`. If one has no
    /// context, all `$n` are unknown.
    ///
    /// Cost: a copy of the context of each value of `USING`.
    pub fn dynamic_sql(
        &self,
        stmt: &PLpgSqlStmt,
        context_of: impl Fn(&PLpgSqlExpr) -> Option<FunctionContext>,
    ) -> FunctionContext {
        let dynamic_params = stmt
            .dynamic_parameters()
            .iter()
            .map(|value| {
                Some(DynamicParam {
                    value: value.clone(),
                    context: context_of(value)?,
                })
            })
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
        FunctionContext {
            function_name: self.function_name.clone(),
            params: Vec::new(),
            plpgsql: Some(PlpgsqlScope::without_names(dynamic_params)),
            // The function runs the dynamic SQL, with its volatility.
            volatility: self.volatility,
        }
    }

    /// The context with `row` as `NEW` and `OLD` of a trigger function: the row type of the
    /// table of the triggers that run it, which only the statements of the file and the
    /// database's triggers tell. Its attributes are the fields of `NEW` and `OLD`, so a table
    /// that the catalog doesn't have yet, like one the file creates after the function, gives
    /// them too, see [`pgls_catalog::RelationInfo::row_type`]. In the context of dynamic SQL,
    /// the values of `USING` read them, see [`Self::dynamic_sql`].
    ///
    /// Cost: a copy of the parameters, and of the context of each value of `USING`.
    pub fn with_trigger_row(&self, row: Arc<TypeInfo>) -> Self {
        let mut context = self.clone();
        if let Some(scope) = &mut context.plpgsql {
            for param in &mut scope.dynamic_params {
                param.context = param.context.with_trigger_row(row.clone());
            }
            scope.trigger_row = Some(row);
        }
        context
    }

    /// What `reference` references of the PL/pgSQL function of `self`: a parameter or
    /// variable, by its `dno`, or a label. The label of a cursor's arguments, like `c` of
    /// `c.arg` in its query, is the cursor. `None` for other references.
    pub fn plpgsql_symbol(&self, reference: &Reference) -> Option<PlpgsqlSymbol> {
        match reference {
            Reference::Variable { index, .. } => {
                let names = &self.plpgsql.as_ref()?.names;
                let variable = names.variables.get(*index)?;
                Some(PlpgsqlSymbol::Datum(variable.dno))
            }
            Reference::Parameter { index, .. } => Some(PlpgsqlSymbol::Datum(*index)),
            Reference::Label { index, .. } => {
                let names = &self.plpgsql.as_ref()?.names;
                match names.labels.get(*index)?.kind {
                    // The label of a cursor's arguments is the cursor.
                    PlpgsqlLabelKind::Cursor(variable) => {
                        Some(PlpgsqlSymbol::Datum(names.variables.get(variable)?.dno))
                    }
                    _ => Some(PlpgsqlSymbol::Label(*index)),
                }
            }
            _ => None,
        }
    }

    /// The row type of the record of `reference`, a [`Reference::Field`], and the field's
    /// column in it, if the row type is known: a composite type or a domain over one, a
    /// `%ROWTYPE`, or `NEW` and `OLD` with the row of the triggers, see
    /// [`Self::with_trigger_row`]. `None` for other references, and a field that the row type
    /// doesn't have.
    ///
    /// Cost: O(variables), a type lookup, and one per domain.
    pub fn plpgsql_field(
        &self,
        reference: &Reference,
        catalog: &Catalog,
        search_path: &[String],
    ) -> Option<(TypeInfo, ColumnInfo)> {
        let Reference::Field { record, name, .. } = reference else {
            return None;
        };
        let record = if *record < self.params.len() {
            PlpgsqlName::Param(*record)
        } else {
            let names = &self.plpgsql.as_ref()?.names;
            PlpgsqlName::Variable(
                names
                    .variables
                    .iter()
                    .position(|variable| variable.dno == *record)?,
            )
        };
        let row = self.plpgsql_row_type(record, catalog, search_path)?;
        let column = row
            .attributes
            .as_ref()?
            .iter()
            .find(|column| column.name == *name)?
            .clone();
        Some((row, column))
    }

    /// The row type of the record that the names `record` name in the PL/pgSQL expression of
    /// this context, if it is known, like `r` and `label.r` of `r.f` and `label.r.f`, or a
    /// parameter: see [`Self::plpgsql_field`]. `None` if they name no record, like a scalar
    /// variable or a label.
    ///
    /// Cost: a lookup of the qualified name, see [`PlpgsqlNames::lookup_qualified_at`], a type
    /// lookup, and one per domain.
    pub fn plpgsql_record_type(
        &self,
        record: &[&str],
        catalog: &Catalog,
        search_path: &[String],
    ) -> Option<TypeInfo> {
        let scope = self.plpgsql.as_ref()?;
        // The lookup takes the field after the record as one more name.
        let names: Vec<&str> = record.iter().copied().chain([""]).collect();
        let (found, taken) = scope.lookup_qualified(&names, &self.params, catalog, search_path)?;
        if taken != record.len() {
            return None;
        }
        self.plpgsql_row_type(found, catalog, search_path)
    }

    /// The row type of the record `record`, if it is known, see [`Self::plpgsql_field`].
    ///
    /// Cost: a type lookup, and one per domain.
    fn plpgsql_row_type(
        &self,
        record: PlpgsqlName,
        catalog: &Catalog,
        search_path: &[String],
    ) -> Option<TypeInfo> {
        match record {
            PlpgsqlName::Param(index) => self.params.get(index)?.row_type(catalog, search_path),
            PlpgsqlName::Variable(index) => {
                self.plpgsql.as_ref()?.row_type(index, catalog, search_path)
            }
            PlpgsqlName::Alias => None,
        }
        .filter(|row| row.kind == Some(TypeKind::Composite))
    }

    /// The statements and expressions of `body`, the PL/pgSQL body of `stmt`, where
    /// [`PlpgsqlBody::locate`] found them, in source order, each with the names in scope at it,
    /// see [`Self::plpgsql`]. Expressions that aren't statements are `SELECT`s of their value, see
    /// [`EmbeddedStatement::into_select`], and so is each argument of a cursor, see
    /// [`StatementLocation::arguments`]. The statements of constant dynamic SQL see none of the
    /// function's names or parameters, see [`EmbeddedKind::PlpgsqlDynamicStatement`]. The context
    /// is `None` where [`Self::plpgsql`] can't read the function. Their names have the targets
    /// of the statements, see [`PlpgsqlNames::targets`]. Empty if the body doesn't compile.
    ///
    /// Cost: O(body) to locate the expressions and the targets, and [`Self::plpgsql`].
    pub fn plpgsql_statements(
        stmt: &NodeEnum,
        body: &PlpgsqlBody,
    ) -> Vec<(EmbeddedStatement, Option<FunctionContext>)> {
        let Some(function) = body.function() else {
            return Vec::new();
        };
        let locations = body.locate(function);
        let mut contexts: FxHashMap<*const PLpgSqlExpr, FunctionContext> =
            PlpgsqlNames::of(stmt, body, &locations.variables, &locations.statements)
                .map(|scopes| scopes.expressions)
                .unwrap_or_default()
                .into_iter()
                .map(|(expr, context)| (std::ptr::from_ref(expr), context))
                .collect();
        // The context of the dynamic SQL of each statement, by its query.
        let dynamic: FxHashMap<*const PLpgSqlExpr, FunctionContext> = match contexts.values().next()
        {
            Some(context) => locations
                .statements
                .iter()
                .filter(|location| !location.dynamic_sql.is_empty())
                .filter_map(|location| {
                    let query = location.stmt.dynamic_query()?;
                    let dynamic = context.dynamic_sql(location.stmt, |value| {
                        contexts.get(&std::ptr::from_ref(value)).cloned()
                    });
                    Some((std::ptr::from_ref(query), dynamic))
                })
                .collect(),
            None => FxHashMap::default(),
        };
        let mut embedded = locations.into_embedded().into_iter().peekable();
        std::iter::from_fn(|| {
            let (expr, statement) = embedded.next()?;
            let address = std::ptr::from_ref(expr);
            let context = match statement.kind {
                EmbeddedKind::PlpgsqlDynamicStatement => dynamic.get(&address).cloned(),
                // The arguments of a cursor share their expression, and come one after another.
                _ if embedded
                    .peek()
                    .is_some_and(|(next, _)| std::ptr::eq(*next, expr)) =>
                {
                    contexts.get(&address).cloned()
                }
                _ => contexts.remove(&address),
            };
            Some((statement, context))
        })
        .collect()
    }

    /// The type of each datum of the PL/pgSQL function `function`, compiled from `stmt` (its
    /// `CREATE FUNCTION`, `CREATE PROCEDURE` or `DO`), by `dno`: of its parameters, of the
    /// variables whose type is certain, see [`PlpgsqlVariable::type_name`], of the variables
    /// declared with a type that libpg_query doesn't know, like a domain, by its name, and of the
    /// records declared with a composite type by its name, like `v users`, which PL/pgSQL
    /// compiles as a record of that type ([`build_datatype`]). A variable declared `x%TYPE` has
    /// the type of `x` ([`plpgsql_parse_wordtype`]), which `names`, the function's names, tell,
    /// see [`PlpgsqlNames::scope_type_copies`]. `locations` are where the datums are declared, by
    /// `dno`, see [`PlpgsqlBody::locate`]; without them, records have no type. `None` for the
    /// others, like `record`, `%ROWTYPE` and rows. Empty if `stmt` is none of these or a
    /// parameter can't be read.
    ///
    /// Cost: a type lookup per parameter and variable, a parse of the type of each record, and
    /// a copy per `%TYPE` variable.
    ///
    /// [`build_datatype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L2068
    /// [`plpgsql_parse_wordtype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1514
    pub fn plpgsql_datum_types(
        stmt: &NodeEnum,
        function: &PLpgSqlFunction,
        locations: &[VariableLocation<'_>],
        names: Option<&PlpgsqlNames>,
        catalog: &Catalog,
        search_path: &[String],
    ) -> Vec<Option<Type>> {
        let Some((_, params, _)) = Self::plpgsql_signature(stmt) else {
            return Vec::new();
        };
        let mut types: Vec<_> = function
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
            .collect();
        // libpg_query compiles a copy of a record as a record of unknown type. Copies come after
        // what they copy, so a copy of a copy has its type already.
        let Some(names) = names else {
            return types;
        };
        for &(variable, copied) in &names.type_copies {
            let Some(dno) = names.variables.get(variable).map(|variable| variable.dno) else {
                continue;
            };
            let source = match copied {
                PlpgsqlName::Variable(of) => names.variables.get(of).map(|of| of.dno),
                PlpgsqlName::Param(of) => Some(of),
                PlpgsqlName::Alias => None,
            };
            let ty = source.and_then(|source| types.get(source).cloned().flatten());
            if let Some(slot) = types.get_mut(dno).filter(|slot| slot.is_none()) {
                *slot = ty;
            }
        }
        types
    }

    /// The type that `declared`, the type of a variable as written, names, like `users`,
    /// `public.pos_int` or the row type of `users%rowtype`, with its kind. `None` for `%TYPE`,
    /// arrays, and names that aren't certain.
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

    /// `declared`, the type of a variable as written, parsed. A relation shares its name with its
    /// row type, so `users%rowtype` names `users` ([`plpgsql_parse_wordrowtype`]). `None` for
    /// `%TYPE`, arrays, and text that isn't a type.
    ///
    /// [`plpgsql_parse_wordrowtype`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L1667
    fn parse_declared_type(declared: &str) -> Option<TypeName> {
        let declared = match declared.rsplit_once('%') {
            Some((relation, suffix)) if suffix.trim().eq_ignore_ascii_case("rowtype") => {
                relation.trim()
            }
            _ => declared,
        };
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
    /// outermost first, with the types as written, and `labels`, the label of each block.
    /// `None` if `stmt` isn't a `CREATE FUNCTION`, `CREATE PROCEDURE` or `DO`, or a parameter
    /// can't be read.
    ///
    /// Only completions use it: the walk and the rules only see bodies that compile.
    ///
    /// Cost: O(variables + declarations of the body), and a parse of the type of each variable,
    /// see [`PlpgsqlVariable::row_type`].
    pub fn uncompiled_plpgsql(
        stmt: &NodeEnum,
        body: &PlpgsqlBody,
        blocks: Vec<Vec<DeclaredVariable>>,
        labels: Vec<Option<String>>,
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
        let mut scopes = vec![Block::new(
            None,
            Some(function_name.clone()),
            vec![0],
            true,
            &variables,
        )];
        for (block, label) in blocks.into_iter().zip(labels) {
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
                let mut variable = PlpgsqlVariable {
                    name,
                    lineno: 0,
                    dno: variables.len(),
                    declared_type: type_name,
                    type_name: None,
                    record: false,
                    kind,
                    declaration: None,
                    row_type_name: None,
                };
                // The written type may be a composite type, whose fields are completed.
                // libpg_query compiles a type outside of `pg_catalog` as a record.
                variable.row_type_name = variable.declared_row_type_name();
                variable.record = variable
                    .row_type_name
                    .as_ref()
                    .is_some_and(|(schema, _)| schema.as_deref() != Some("pg_catalog"));
                variable.type_name = variable.declared_type.clone();
                variables.push(variable);
            }
            scopes.push(Block::new(Some(parent), label, indices, false, &variables));
        }
        let block = scopes.len() - 1;
        let names = PlpgsqlNames {
            variables,
            parameters: Vec::new(),
            blocks: scopes,
            labels: Vec::new(),
            aliases: Some(PlpgsqlNamesBuilder::aliases(body.split(), body.value())),
            targets: Vec::new(),
            type_copies: Vec::new(),
            // Only completions read these names, and they don't depend on it.
            variable_conflict: None,
            dml_trigger: false,
            relid: None,
        };
        Some(FunctionContext {
            function_name,
            params,
            plpgsql: Some(PlpgsqlScope {
                names: Arc::new(names),
                block,
                declared_before: usize::MAX,
                trigger_row: None,
                dynamic_params: Vec::new(),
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
    /// The block of names of each block of the body, by its address.
    stmt_blocks: FxHashMap<*const PLpgSqlStmtBlock, usize>,
    labels: Vec<PlpgsqlLabel>,
    /// The statement of each label, by its index in `statements`. `None` for the label of the
    /// function's block, [`PLpgSqlFunction::action`].
    label_statements: Vec<Option<usize>>,
    /// The statements in the order of [`PLpgSqlFunction::statements`], each with the innermost
    /// block of names around it.
    statements: Vec<(&'f PLpgSqlStmt, usize)>,
}

/// An expression, the innermost block of names around it, and the `dno` below which variables
/// are declared before it.
type ExprScope<'f> = (&'f PLpgSqlExpr, usize, usize);

impl<'f> PlpgsqlNamesBuilder<'f> {
    /// `label` is the label of the function's own names, its name. `params` are the
    /// parameters, which are the first datums. `body` is the body that compiles to `function`.
    /// `locations` are where the datums are declared, by `dno`, and `statements` where the
    /// statements are, for [`PlpgsqlNames::targets`].
    fn build(
        function: &'f PLpgSqlFunction,
        label: &str,
        params: &[FunctionParam],
        body: &PlpgsqlBody,
        locations: &[VariableLocation<'_>],
        statements: &[StatementLocation<'_>],
    ) -> (PlpgsqlNames, Vec<ExprScope<'f>>) {
        let split = body.split();
        let mut variables = Vec::new();
        let mut variable_of_dno = Vec::with_capacity(function.datums.len());
        for (dno, datum) in function.datums.iter().enumerate() {
            let variable = match &datum.node {
                // Parameters are `FunctionContext::params`.
                _ if dno < params.len() => None,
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
            stmt_blocks: FxHashMap::default(),
            labels: Vec::new(),
            label_statements: Vec::new(),
            statements: Vec::new(),
        };
        let scopes = builder.walk(label);
        let declared = builder.alias_scopes(split);
        let dml_trigger = function.fn_is_trigger() == PLpgSqlTrigtype::PlpgsqlDmlTrigger;
        let mut names = PlpgsqlNames {
            variables: std::mem::take(&mut builder.variables),
            parameters: body.parameter_names().to_vec(),
            blocks: std::mem::take(&mut builder.blocks),
            labels: std::mem::take(&mut builder.labels),
            aliases: Some(Self::aliases(split, body.value())),
            targets: Vec::new(),
            type_copies: Vec::new(),
            dml_trigger,
            relid: dml_trigger.then(|| body.plpgsql_check_relid()).flatten(),
            variable_conflict: match function.resolve_option() {
                PLpgSqlResolveOption::PlpgsqlResolveVariable => Some(VariableConflict::UseVariable),
                PLpgSqlResolveOption::PlpgsqlResolveColumn => Some(VariableConflict::UseColumn),
                // libpg_query compiles with the setting's default, `error`, so only the body
                // tells whether the option sets it.
                PLpgSqlResolveOption::PlpgsqlResolveError
                | PLpgSqlResolveOption::PlpgsqlResolveOptionUndefined => {
                    Self::sets_variable_conflict(split, body.value())
                        .then_some(VariableConflict::Error)
                }
            },
        };
        names.scope_aliases(declared, body, params);
        let labelled = names.scope_type_copies(params);
        // The `x` of `x%TYPE`, and the label of `label.x%TYPE`.
        let parts = |variable: usize| {
            let variable = names.variables.get(variable)?;
            let range = locations.get(variable.dno)?.declared_type_range?;
            Some(body.name_parts(range))
        };
        let mut copies = Vec::new();
        for &(variable, copied) in &names.type_copies {
            if let Some([(_, first), .., (_, last)] | [(_, first @ last)]) =
                parts(variable).as_deref()
            {
                copies.extend(copied.reference(first.cover(*last)));
            }
        }
        for (variable, label) in labelled {
            let first = parts(variable).and_then(|parts| Some(parts.first()?.1));
            copies.extend(first.and_then(|span| Self::label_reference(label, span)));
        }
        names.targets.extend(copies);
        builder.name_statements(&mut names, body, statements, params);
        (names, scopes)
    }

    /// Fills in where the statements of the body, located at `statements` (see
    /// [`PlpgsqlBody::locate`]), name variables and labels: [`PlpgsqlNames::targets`] and the
    /// declarations of the labels. `names` are the names that the builder built, with their
    /// aliases, since the label of a qualified target is looked up like in an expression.
    /// `params` are the function's parameters.
    ///
    /// Cost: O(statement) per statement, see [`PlpgsqlBody::named_variables`], and with labels,
    /// a lookup per qualified target, `EXIT` and `CONTINUE` with a label, and O(log pieces) per
    /// label, see [`PlpgsqlBody::label_names`].
    fn name_statements(
        &self,
        names: &mut PlpgsqlNames,
        body: &PlpgsqlBody,
        statements: &[StatementLocation<'_>],
        params: &[FunctionParam],
    ) {
        let function = self.function;
        let labels = !names.labels.is_empty();
        // The names and targets of the aliases, see [`PlpgsqlNames::scope_aliases`].
        let mut targets = std::mem::take(&mut names.targets);
        for (index, location) in statements.iter().enumerate() {
            // The block around the statement, if the walk visited it at this index.
            let block = self
                .statements
                .get(index)
                .filter(|(stmt, _)| std::ptr::eq(*stmt, location.stmt))
                .map(|&(_, block)| block);
            for (dno, span) in body.named_variables(location, function) {
                targets.extend(self.reference(dno, span, params.len()));
                // The label of `label.x`, as an expression would look it up.
                let Some(block) = block.filter(|_| labels) else {
                    continue;
                };
                let parts = body.name_parts(span);
                let words: Vec<&str> = parts.iter().map(|(name, _)| name.as_str()).collect();
                if words.len() < 2 {
                    continue;
                }
                let label = names
                    .lookup_qualified_at(block, usize::MAX, &words, params, None)
                    .and_then(|(_, block)| names.blocks.get(block?)?.declared_label);
                if let (Some(label), Some((_, span))) = (label, parts.first()) {
                    targets.extend(Self::label_reference(label, *span));
                }
            }
            if let (Some(Stmt::StmtExit(exit)), Some(block), Some(piece)) =
                (&location.stmt.node, block, location.piece)
                && !exit.label.is_empty()
                && let Some(label) = names.label_at(block, &exit.label)
                && let (_, Some(span)) = body.label_names(piece, &exit.label)
            {
                targets.extend(Self::label_reference(label, span));
            }
        }
        // The `<<label>>` of each block or loop, and the label after its `END`.
        for (index, label) in names.labels.iter_mut().enumerate() {
            match label.kind {
                // The function's name in its signature.
                PlpgsqlLabelKind::Function => {
                    label.declaration = body.name().filter(|_| !statements.is_empty());
                    continue;
                }
                // The cursor declares its name.
                PlpgsqlLabelKind::Cursor(_) => continue,
                PlpgsqlLabelKind::Block | PlpgsqlLabelKind::Loop => {}
            }
            let piece = match self.label_statements.get(index).copied().flatten() {
                Some(at) => statements
                    .get(at)
                    .filter(|location| {
                        self.statements
                            .get(at)
                            .is_some_and(|(stmt, _)| std::ptr::eq(*stmt, location.stmt))
                    })
                    .and_then(|location| location.piece),
                None => body.split().outermost_block(),
            };
            let Some(piece) = piece.filter(|_| !statements.is_empty()) else {
                continue;
            };
            let (declaration, end) = body.label_names(piece, &label.name);
            label.declaration = declaration;
            targets.extend(end.and_then(|span| Self::label_reference(index, span)));
        }
        targets.sort_by_key(|target: &Reference| target.location());
        names.targets = targets;
    }

    /// The reference by the name at `span` to the label at `index` of [`PlpgsqlNames::labels`].
    fn label_reference(index: usize, span: TextRange) -> Option<Reference> {
        Some(Reference::Label {
            location: i32::try_from(u32::from(span.start())).ok()?,
            span: Some(span),
            index,
        })
    }

    /// The reference by the name at `span` to the datum `dno`: a parameter, which are the first
    /// `params` datums, a variable, or a field of a record. `None` for other datums, like the row
    /// of an `INTO` list.
    fn reference(&self, dno: usize, span: TextRange, params: usize) -> Option<Reference> {
        if let Some(Datum::Recfield(field)) = &self.function.datums.get(dno)?.node {
            return Some(Reference::Field {
                location: i32::try_from(u32::from(span.start())).ok()?,
                span: Some(span),
                record: usize::try_from(field.recparentno).ok()?,
                name: field.fieldname.clone(),
            });
        }
        let name = if dno < params {
            PlpgsqlName::Param(dno)
        } else {
            PlpgsqlName::Variable(self.variable_of_dno.get(dno).copied().flatten()?)
        };
        name.reference(span)
    }

    /// Where each `ALIAS FOR` declaration of `split`, the split of the body, is among the
    /// names: its block, and the variable that its section declares last before it, see
    /// [`AliasScope`]. The blocks of the split are those of the tree in source order: the
    /// function's block, unless PL/pgSQL wraps it in one of its own ([`add_dummy_return`]), then
    /// the blocks of [`PLpgSqlFunction::statements`]. `None` for an alias whose block or
    /// section doesn't match.
    ///
    /// Cost: O(pieces + statements + declarations × declarations of its section).
    ///
    /// [`add_dummy_return`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_comp.c#L940
    fn alias_scopes(&self, split: &PlpgsqlSplit) -> Vec<Option<(usize, Option<usize>)>> {
        let function = self.function;
        let wrapped = function
            .action
            .as_ref()
            .is_some_and(|action| action.lineno == 0);
        let tree: Vec<&PLpgSqlStmtBlock> = function
            .action
            .iter()
            .filter(|_| !wrapped)
            .chain(function.statements().filter_map(|stmt| match &stmt.node {
                Some(Stmt::StmtBlock(block)) => Some(block),
                _ => None,
            }))
            .collect();
        let pieces: Vec<usize> = split
            .pieces
            .iter()
            .enumerate()
            .filter(|(_, piece)| {
                piece.kind == PlpgsqlPieceKind::Statement(PlpgsqlStatementKind::Block)
            })
            .map(|(index, _)| index)
            .collect();
        let matched = tree.len() == pieces.len();
        let cursor_arguments = function.cursor_arguments();
        let block_piece =
            |declaration: &PlpgsqlDeclaration| split.pieces.get(declaration.piece)?.parent;
        split
            .declarations
            .iter()
            .enumerate()
            .filter(|(_, declaration)| declaration.kind == PlpgsqlDeclarationKind::Alias)
            .map(|(index, alias)| {
                let piece = block_piece(alias).filter(|_| matched)?;
                let stmt_block = *tree.get(pieces.binary_search(&piece).ok()?)?;
                let block = *self.stmt_blocks.get(&std::ptr::from_ref(stmt_block))?;
                // The variables of the section, in the order of their declarations.
                let dnos: Vec<usize> = stmt_block
                    .initvarnos
                    .iter()
                    .filter(|dno| !cursor_arguments.contains(dno))
                    .filter_map(|&dno| usize::try_from(dno).ok())
                    .collect();
                let section: Vec<usize> = split
                    .declarations
                    .iter()
                    .enumerate()
                    .filter(|(_, declaration)| {
                        matches!(
                            declaration.kind,
                            PlpgsqlDeclarationKind::Variable | PlpgsqlDeclarationKind::Cursor
                        ) && block_piece(declaration) == Some(piece)
                    })
                    .map(|(index, _)| index)
                    .collect();
                if section.len() != dnos.len() {
                    return None;
                }
                let after = section
                    .iter()
                    .zip(dnos)
                    .take_while(|(declaration, _)| **declaration < index)
                    .last()
                    .map(|(_, dno)| dno);
                Some((block, after))
            })
            .collect()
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
        self.blocks.push(Block::new(
            parent,
            (!label.is_empty()).then(|| label.to_owned()),
            variables,
            implicit,
            &self.variables,
        ));
        index
    }

    /// Declares the label of the blocks of names `blocks`, of a `kind` on line `lineno`, if they
    /// have one, see [`PlpgsqlLabel`]. `statement` is the index of the statement in
    /// [`Self::statements`], `None` for the function's block and for the labels that no
    /// statement declares, of the function and of cursors.
    fn declare_label(
        &mut self,
        blocks: &[usize],
        kind: PlpgsqlLabelKind,
        lineno: i32,
        statement: Option<usize>,
    ) {
        let Some(name) = blocks
            .first()
            .and_then(|&block| self.blocks.get(block)?.label.clone())
        else {
            return;
        };
        let index = self.labels.len();
        self.labels.push(PlpgsqlLabel {
            name,
            kind,
            lineno,
            declaration: None,
        });
        self.label_statements.push(statement);
        for &block in blocks {
            if let Some(block) = self.blocks.get_mut(block) {
                block.declared_label = Some(index);
            }
        }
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
        self.declare_label(&[root], PlpgsqlLabelKind::Function, 0, None);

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
            let (body, handlers) = self.push_block_of(root, action, &arguments, None);
            self.push_children(
                &mut stack,
                action.body.iter(),
                body,
                action.exceptions.iter().flat_map(|block| &block.exc_list),
                handlers,
            );
        }
        while let Some((stmt, block)) = stack.pop() {
            let at = self.statements.len();
            self.statements.push((stmt, block));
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
                    let (body, handlers) = self.push_block_of(block, n, &arguments, Some(at));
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
                    self.declare_label(&[loop_], PlpgsqlLabelKind::Loop, n.lineno, Some(at));
                    self.push_children(&mut stack, n.body.iter(), loop_, [].iter(), loop_);
                }
                Some(Stmt::StmtForc(n)) => {
                    self.set_kind(&[n.var_dno], PlpgsqlVariableKind::LoopVariable);
                    let loop_ = self.push_block(Some(block), &n.label, Self::dno(n.var_dno), false);
                    self.declare_label(&[loop_], PlpgsqlLabelKind::Loop, n.lineno, Some(at));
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
                    self.declare_label(&[loop_], PlpgsqlLabelKind::Loop, stmt.lineno(), Some(at));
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
                if let (Some(Some(variable)), Some(Datum::Var(var))) =
                    (self.variable_of_dno.get(dno).copied(), &datum.node)
                {
                    let kind = PlpgsqlLabelKind::Cursor(variable);
                    self.declare_label(&[cursor], kind, var.lineno, None);
                }
                scopes.push((query, cursor, dno));
            }
        }
        // Statement expressions after those of the datums, like `PLpgSQLFunction::expressions`.
        scopes.extend(statements);
        scopes
    }

    /// Adds the block of names of `n` under `parent`, and that of its exception section, which
    /// also has `SQLSTATE` and `SQLERRM`. Returns both. PL/pgSQL adds these to the names of the
    /// block ([`exception_sect`]), so the section has the block's label too. `statement` is the
    /// index of the block in [`Self::statements`], `None` for the function's block.
    ///
    /// [`exception_sect`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L2316
    fn push_block_of(
        &mut self,
        parent: usize,
        n: &pgls_query::protobuf::PLpgSqlStmtBlock,
        cursor_arguments: &[usize],
        statement: Option<usize>,
    ) -> (usize, usize) {
        let declared = n
            .initvarnos
            .iter()
            .filter_map(|&dno| Self::dno(dno))
            .filter(|dno| !cursor_arguments.contains(dno));
        let body = self.push_block(Some(parent), &n.label, declared, false);
        self.stmt_blocks.insert(std::ptr::from_ref(n), body);
        let handlers = match &n.exceptions {
            Some(exceptions) => {
                let special = [exceptions.sqlstate_varno, exceptions.sqlerrm_varno];
                self.set_kind(&special, PlpgsqlVariableKind::Special);
                self.push_block(
                    Some(body),
                    &n.label,
                    special.into_iter().filter_map(Self::dno),
                    true,
                )
            }
            None => body,
        };
        self.declare_label(
            &[body, handlers],
            PlpgsqlLabelKind::Block,
            n.lineno,
            statement,
        );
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
    /// declare ([`decl_aliasitem`]), one per declaration, in their order, without their block,
    /// see [`PlpgsqlNames::scope_aliases`].
    ///
    /// [`decl_aliasitem`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L655
    fn aliases(split: &PlpgsqlSplit, body: &str) -> Vec<PlpgsqlAlias> {
        split
            .declarations
            .iter()
            .filter(|declaration| declaration.kind == PlpgsqlDeclarationKind::Alias)
            .map(|declaration| {
                let name = body
                    .get(std::ops::Range::<usize>::from(declaration.name))
                    .map(|name| Identifier::new(name).name())
                    .unwrap_or_default();
                // The names of the target, or the parameter `$n`.
                let target = declaration.alias_for.and_then(|target| {
                    let tokens = split.tokens.get(split.token_index(target.start())..)?;
                    let names: Vec<String> = tokens
                        .iter()
                        .take_while(|token| token.range.end() <= target.end())
                        .filter_map(|token| {
                            let text = body.get(std::ops::Range::<usize>::from(token.range))?;
                            if token.is_word() {
                                Some(Identifier::new(text).name())
                            } else {
                                text.starts_with('$').then(|| text.to_owned())
                            }
                        })
                        .collect();
                    (1..=3).contains(&names.len()).then_some(names)
                });
                PlpgsqlAlias {
                    name,
                    target,
                    declaration: None,
                    scope: None,
                }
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

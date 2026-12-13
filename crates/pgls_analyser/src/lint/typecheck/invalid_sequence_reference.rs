use crate::{LinterDiagnostic, LinterRule, LinterRuleContext};
use pgls_analyse::{RuleSource, declare_lint_rule};
use pgls_catalog::{ClassKind, Lookup, RelationKind};
use pgls_console::markup;
use pgls_diagnostics::Severity;
use pgls_query::protobuf::{FuncCall, Node, a_const::Val};
use pgls_query::{Identifier, NodeEnum, NodeRef, QualifiedName};

declare_lint_rule! {
    /// `nextval`, `currval` or `setval` of a relation that isn't a sequence.
    ///
    /// The sequence functions take the sequence as a `regclass`, usually a string like
    /// `nextval('orders_id_seq')`. Postgres looks the name up when it parses the call, so any
    /// relation is accepted, and fails only when the call runs and opens the relation as a
    /// sequence ([`sequence_open`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/access/sequence/sequence.c#L37)):
    /// often a table named instead of its sequence.
    ///
    /// The rule checks the calls of the built-in functions with a constant name, in any
    /// statement and in function bodies. The name may be cast to `text` or `varchar`, which
    /// Postgres converts to `regclass` when the call runs ([`text_regclass`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/regproc.c#L1774)).
    /// A name that isn't certainly a table, a view, a materialized view, a foreign table, an
    /// index or a composite type isn't reported.
    ///
    /// ## Examples
    ///
    /// ### Invalid
    ///
    /// ```sql,expect_diagnostic
    /// create table orders (id int8 primary key, total numeric);
    /// insert into orders values (nextval('orders'), 10);
    /// ```
    ///
    /// ### Valid
    ///
    /// ```sql
    /// create sequence orders_id_seq;
    /// create table orders (id int8 primary key, total numeric);
    /// insert into orders values (nextval('orders_id_seq'), 10);
    /// ```
    ///
    pub InvalidSequenceReference {
        version: "next",
        name: "invalidSequenceReference",
        severity: Severity::Error,
        recommended: true,
        sources: &[RuleSource::PlpgsqlCheck("not-a-sequence")],
    }
}

impl LinterRule for InvalidSequenceReference {
    type Options = ();

    const IN_PLPGSQL_BODIES: bool = true;

    fn run(ctx: &LinterRuleContext<Self>) -> Vec<LinterDiagnostic> {
        let search_path = ctx.session().search_path();
        let mut diagnostics = Vec::new();
        for node in ctx.stmt().iter() {
            let NodeRef::FuncCall(call) = node else {
                continue;
            };
            let Some((function, (name, location))) =
                Self::sequence_function(call).zip(call.args.first().and_then(Self::name_constant))
            else {
                continue;
            };
            // A function of the user with the name could be called instead.
            let Lookup::Found(functions) = ctx.catalog().functions(None, function, search_path)
            else {
                continue;
            };
            if functions
                .iter()
                .any(|function| function.schema != "pg_catalog")
            {
                continue;
            }
            // A number is the OID of the relation, which we don't know.
            if name.trim() == "-" || name.trim().bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            let Some(names) = Identifier::split_names(name) else {
                continue;
            };
            let (schema, relation_name) = match names.as_slice() {
                [relation] => (None, relation),
                [schema, relation] | [_, schema, relation] => (Some(schema.as_str()), relation),
                _ => continue,
            };
            let Lookup::Found(kind) = ctx.catalog().class(schema, relation_name, search_path)
            else {
                continue;
            };
            // A relation of another kind may be a sequence.
            if kind == ClassKind::Relation(RelationKind::Other) {
                continue;
            }
            let span = ctx.tokens().and_then(|tokens| tokens.range_at(location));
            let kind = kind.noun();
            let relation = relation_name.as_str();
            diagnostics.push(
                LinterDiagnostic::new(
                    rule_category!(),
                    span,
                    markup! {
                        <Emphasis>{relation}</Emphasis>" is "{kind}", not a sequence."
                    },
                )
                .detail(
                    None,
                    markup! { <Emphasis>{function}</Emphasis>" fails when it runs, because it can only open a sequence." },
                )
                .note("Name the sequence, like the one that pg_get_serial_sequence returns for an identity or serial column."),
            );
        }
        diagnostics
    }
}

impl InvalidSequenceReference {
    /// The name of the built-in sequence function that `call` calls with the number of
    /// arguments it takes.
    fn sequence_function(call: &FuncCall) -> Option<&'static str> {
        let name = QualifiedName::of(&call.funcname)?.builtin()?;
        let function = match (name, call.args.len()) {
            ("nextval", 1) => "nextval",
            ("currval", 1) => "currval",
            ("setval", 2 | 3) => "setval",
            _ => return None,
        };
        (!call.func_variadic).then_some(function)
    }

    /// The text and the location of a string constant, as written or cast to `regclass`,
    /// `text` or `varchar`, which the sequence functions take as a `regclass` (`pg_cast` has
    /// implicit casts to it from `text` and `varchar`, not from `name` or `bpchar`).
    fn name_constant(arg: &Node) -> Option<(&str, i32)> {
        let constant = match arg.node.as_ref()? {
            NodeEnum::AConst(constant) => constant,
            NodeEnum::TypeCast(cast) => {
                let type_name = cast.type_name.as_ref()?;
                // A cast to `varchar(n)` can cut the name off.
                if !type_name.array_bounds.is_empty()
                    || !type_name.typmods.is_empty()
                    || !matches!(
                        QualifiedName::of_type_name(type_name)?.builtin()?,
                        "regclass" | "text" | "varchar"
                    )
                {
                    return None;
                }
                return Self::name_constant(cast.arg.as_deref()?);
            }
            _ => return None,
        };
        match constant.val.as_ref()? {
            Val::Sval(value) => Some((value.sval.as_str(), constant.location)),
            _ => None,
        }
    }
}

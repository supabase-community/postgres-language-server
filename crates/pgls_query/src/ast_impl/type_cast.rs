use crate::{
    NodeEnum, NodeRef,
    protobuf::{AConst, BoolExprType, Boolean, ParamRef, TypeCast, a_const},
};

/// How many casts around a constant [`NodeEnum::constant`] looks through.
const CASTS_MAX: usize = 100;

/// How many `NOT`s and casts around a constant [`NodeEnum::folded_constant`] looks through.
const FOLDS_MAX: usize = 100;

impl TypeCast {
    /// The parameter of a typed literal like `at $1` or `timestamp $1`, which only libpg_query
    /// reads: its patch `01_parser_additional_param_ref_support` adds `func_name PARAM` and
    /// `ConstTypename PARAM` to `AexprConst`, and makes a cast without a location
    /// (`makeParamRefCast`). Postgres takes only a string there ([`AexprConst`]), so it rejects
    /// the parameter. Where the parameter is a placeholder, like psql's `at :x`, the statement
    /// has what the host writes there: a name, like the alias of `at a0`, or a string, like the
    /// typed literal `timestamp '2026-01-01'`.
    ///
    /// [`AexprConst`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L17354
    pub fn literal_parameter(&self) -> Option<&ParamRef> {
        if self.location >= 0 {
            return None;
        }
        match self.arg.as_deref()?.node.as_ref()? {
            NodeEnum::ParamRef(param) => Some(param),
            _ => None,
        }
    }
}

impl NodeEnum {
    /// The constant that the expression is, also as the argument of casts, like `'c'`,
    /// `'c'::refcursor` and `refcursor 'c'`. `None` for any other expression, and after
    /// [`CASTS_MAX`] casts.
    pub fn constant(&self) -> Option<&AConst> {
        let mut node = self;
        for _ in 0..CASTS_MAX {
            match node {
                NodeEnum::AConst(constant) => return Some(constant),
                NodeEnum::TypeCast(cast) => node = cast.arg.as_deref()?.node.as_ref()?,
                _ => return None,
            }
        }
        tracing::warn!("stopped looking for a constant after {CASTS_MAX} casts");
        None
    }

    /// The value that the expression certainly has without a catalog: a constant, also in
    /// parentheses, which the parser drops, and with a minus before a number, which the parser
    /// makes part of it ([`doNegate`]), `NOT` on a boolean constant, and a cast of a boolean or
    /// integer to its own type, written as `boolean`, `int` or `integer`, or as `bool` or `int4`
    /// in `pg_catalog` ([`TypeName::is_catalog_type`]). `NULL` has no value here.
    ///
    /// Anything else may have another value, and is `None`: an operator can be redefined, by
    /// one in a schema that the search path puts before `pg_catalog`, so `1 + 1` and `+1` may
    /// not be `2` and `1`, the names `bool` and `int4` are looked up in the search path too,
    /// and a cast to another type, like `'t'::boolean`, calls a function of that type. Also
    /// `None` after [`FOLDS_MAX`] `NOT`s and casts.
    ///
    /// [`doNegate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L19153
    /// [`TypeName::is_catalog_type`]: crate::protobuf::TypeName::is_catalog_type
    pub fn folded_constant(&self) -> Option<a_const::Val> {
        let mut node = self;
        let mut negated = false;
        // The type that the `NOT`s and casts around the constant need it to have.
        let mut ty: Option<&str> = None;
        for _ in 0..FOLDS_MAX {
            let needs = match node {
                NodeEnum::AConst(constant) => {
                    return match (constant.val.clone()?, ty) {
                        (a_const::Val::Boolval(Boolean { boolval }), None | Some("bool")) => {
                            Some(a_const::Val::Boolval(Boolean {
                                boolval: boolval != negated,
                            }))
                        }
                        (value @ a_const::Val::Ival(_), None | Some("int4")) | (value, None) => {
                            Some(value)
                        }
                        _ => None,
                    };
                }
                NodeEnum::BoolExpr(expr) if expr.boolop() == BoolExprType::NotExpr => {
                    let [arg] = expr.args.as_slice() else {
                        return None;
                    };
                    negated = !negated;
                    node = arg.node.as_ref()?;
                    "bool"
                }
                NodeEnum::TypeCast(cast) => {
                    let type_name = cast.type_name.as_ref()?;
                    let needs = ["bool", "int4"]
                        .into_iter()
                        .find(|name| type_name.is_catalog_type(name))?;
                    node = cast.arg.as_deref()?.node.as_ref()?;
                    needs
                }
                _ => return None,
            };
            if ty.is_some_and(|ty| ty != needs) {
                return None;
            }
            ty = Some(needs);
        }
        tracing::warn!("stopped folding a constant after {FOLDS_MAX} NOTs and casts");
        None
    }

    /// The parameters of the typed literals in the tree, see [`TypeCast::literal_parameter`].
    ///
    /// Cost: one walk over the tree.
    pub fn literal_parameters(&self) -> impl Iterator<Item = &ParamRef> {
        self.iter().filter_map(|node| match node {
            NodeRef::TypeCast(cast) => cast.literal_parameter(),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    fn literal_parameters(sql: &str) -> Vec<i32> {
        crate::parse(sql)
            .unwrap()
            .into_root()
            .unwrap()
            .literal_parameters()
            .map(|param| param.number)
            .collect()
    }

    #[test]
    fn parameters_after_a_type_name() {
        assert_eq!(
            literal_parameters("select at $1, int $2, interval $3"),
            [1, 2, 3]
        );
        assert_eq!(
            literal_parameters("select numeric(10, 2) $1, s.t $2"),
            [1, 2]
        );
        assert_eq!(
            literal_parameters("select $1::at, cast($2 as int), at 'x', a $3 from t"),
            [3]
        );
    }
}

use crate::{
    NodeEnum, NodeRef,
    protobuf::{AConst, BoolExprType, Boolean, Float, Integer, ParamRef, TypeCast, a_const},
};

/// How many casts around a constant [`NodeEnum::constant`] looks through.
const CASTS_MAX: usize = 100;

/// How many `NOT`s and casts around a constant [`NodeEnum::folded_constant`] looks through.
const FOLDS_MAX: usize = 100;

/// The integer types of `pg_catalog` that [`NodeEnum::folded_constant`] folds casts to, with
/// their ranges.
const INTEGER_TYPES: [(&str, i128, i128); 3] = [
    ("int2", i16::MIN as i128, i16::MAX as i128),
    ("int4", i32::MIN as i128, i32::MAX as i128),
    ("int8", i64::MIN as i128, i64::MAX as i128),
];

/// The value that an expression certainly has without a catalog, see
/// [`NodeEnum::folded_constant`].
#[derive(Debug, Clone, PartialEq)]
pub enum FoldedConstant {
    /// `NULL`, also with casts and `NOT`s, which keep it.
    Null,
    Bool(bool),
    /// An integer, see [`AConst::integer`].
    Integer(i128),
    /// A cast of an integer out of the range of its type, which raises an error.
    OutOfRange,
    /// Any other constant, without casts, like a string.
    Other(a_const::Val),
}

impl AConst {
    /// The value of an integer constant: an `integer`, or digits beyond its range, which the
    /// parser keeps as a string with the minus before them ([`doNegate`]), and Postgres reads as
    /// a `bigint` or a `numeric` ([`make_const`]). `None` for other constants, like `1.5`, and
    /// beyond 38 digits.
    ///
    /// [`doNegate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L19153
    /// [`make_const`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_node.c#L380
    pub fn integer(&self) -> Option<i128> {
        match self.val.as_ref()? {
            a_const::Val::Ival(Integer { ival }) => Some(i128::from(*ival)),
            a_const::Val::Fval(Float { fval }) => {
                let digits = fval.strip_prefix('-').unwrap_or(fval);
                if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                fval.parse().ok()
            }
            _ => None,
        }
    }
}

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
    /// makes part of it ([`doNegate`]), `NOT` on a boolean constant or `NULL`, and casts of a
    /// boolean to `boolean` and of an integer to `smallint`, `integer` or `bigint`, written as
    /// these keywords, `int`, or with the schema `pg_catalog` ([`TypeName::is_catalog_type`]).
    /// A cast of an integer out of the range of its type raises an error, and a cast of `NULL`
    /// is `NULL`.
    ///
    /// Anything else may have another value, and is `None`: an operator can be redefined, by
    /// one in a schema that the search path puts before `pg_catalog`, so `1 + 1` and `+1` may
    /// not be `2` and `1`, the names `bool` and `int4` are looked up in the search path too,
    /// and other casts, like `'t'::boolean` or `1.5::int`, call a function of a type. Also
    /// `None` after [`FOLDS_MAX`] `NOT`s and casts.
    ///
    /// [`doNegate`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/gram.y#L19153
    /// [`TypeName::is_catalog_type`]: crate::protobuf::TypeName::is_catalog_type
    pub fn folded_constant(&self) -> Option<FoldedConstant> {
        let mut node = self;
        let mut negated = false;
        // Whether the `NOT`s and casts around the constant need a boolean.
        let mut boolean = false;
        // The range of the narrowest integer type that the casts around the constant need.
        let mut range: Option<(i128, i128)> = None;
        for _ in 0..FOLDS_MAX {
            match node {
                NodeEnum::AConst(constant) => {
                    if constant.isnull {
                        return Some(FoldedConstant::Null);
                    }
                    let value = constant.val.as_ref()?;
                    return match (value, constant.integer()) {
                        (a_const::Val::Boolval(Boolean { boolval }), _) if range.is_none() => {
                            Some(FoldedConstant::Bool(*boolval != negated))
                        }
                        (_, Some(integer)) if !boolean => Some(match range {
                            Some((min, max)) if !(min..=max).contains(&integer) => {
                                FoldedConstant::OutOfRange
                            }
                            _ => FoldedConstant::Integer(integer),
                        }),
                        (_, None) if !boolean && range.is_none() => {
                            Some(FoldedConstant::Other(value.clone()))
                        }
                        _ => None,
                    };
                }
                NodeEnum::BoolExpr(expr) if expr.boolop() == BoolExprType::NotExpr => {
                    let [arg] = expr.args.as_slice() else {
                        return None;
                    };
                    if range.is_some() {
                        return None;
                    }
                    boolean = true;
                    negated = !negated;
                    node = arg.node.as_ref()?;
                }
                NodeEnum::TypeCast(cast) => {
                    let type_name = cast.type_name.as_ref()?;
                    if type_name.is_catalog_type("bool") {
                        if range.is_some() {
                            return None;
                        }
                        boolean = true;
                    } else {
                        let (_, min, max) = INTEGER_TYPES
                            .into_iter()
                            .find(|(name, _, _)| type_name.is_catalog_type(name))?;
                        if boolean {
                            return None;
                        }
                        range = Some(range.map_or((min, max), |(other_min, other_max)| {
                            (min.max(other_min), max.min(other_max))
                        }));
                    }
                    node = cast.arg.as_deref()?.node.as_ref()?;
                }
                _ => return None,
            }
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

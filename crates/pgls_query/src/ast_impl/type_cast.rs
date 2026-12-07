use crate::{
    NodeEnum, NodeRef,
    protobuf::{AConst, ParamRef, TypeCast},
};

/// How many casts around a constant [`NodeEnum::constant`] looks through.
const CASTS_MAX: usize = 100;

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

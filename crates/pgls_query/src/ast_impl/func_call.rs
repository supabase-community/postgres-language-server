use crate::{
    FormatString, NodeEnum, QualifiedName,
    protobuf::{CoercionForm, FuncCall, a_const},
};

impl FuncCall {
    /// The format string of a call of Postgres' `format()`, like `'%s = %L'` in
    /// `format('%s = %L', k, v)`, if it is a string literal, also one cast to `text`. Calls with
    /// named arguments or aggregate clauses have none: Postgres rejects them before it runs
    /// `format()`.
    ///
    /// An unqualified `format` is the built-in function, since `pg_catalog` comes first on the
    /// search path, unless the catalog has a `format` function in another schema that the
    /// arguments match better. Callers check that.
    pub fn format_string(&self) -> Option<FormatString<'_>> {
        if QualifiedName::of(&self.funcname)?.builtin()? != "format"
            || self.funcformat() != CoercionForm::CoerceExplicitCall
            || self.agg_star
            || self.agg_distinct
            || self.agg_within_group
            || self.agg_filter.is_some()
            || self.over.is_some()
            || !self.agg_order.is_empty()
            || self
                .args
                .iter()
                .any(|arg| matches!(arg.node, Some(NodeEnum::NamedArgExpr(_))))
        {
            return None;
        }

        let mut format = self.args.first()?.node.as_ref()?;
        if let NodeEnum::TypeCast(cast) = format {
            let type_name = cast.type_name.as_ref()?;
            if QualifiedName::of_type_name(type_name)?.builtin()? != "text"
                || !type_name.array_bounds.is_empty()
            {
                return None;
            }
            format = cast.arg.as_deref()?.node.as_ref()?;
        }
        match format {
            NodeEnum::AConst(constant) => match constant.val.as_ref()? {
                a_const::Val::Sval(text) => Some(FormatString::new(&text.sval)),
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::NodeRef;

    fn format_strings(sql: &str) -> Vec<String> {
        let root = crate::parse(sql).unwrap().into_root().unwrap();
        root.iter()
            .filter_map(|node| match node {
                NodeRef::FuncCall(call) => call.format_string(),
                _ => None,
            })
            .map(|format| format.text().to_owned())
            .collect()
    }

    #[test]
    fn literal_format_strings() {
        assert_eq!(
            format_strings(
                "select format('%s', 1), pg_catalog.format(E'%s\\n'), format($f$%I$f$::text, x), \
                 format('%s', variadic array[1])"
            ),
            ["%s", "%s\n", "%I", "%s"]
        );
    }

    #[test]
    fn other_calls() {
        assert!(
            format_strings(
                "select format(x, 1), format(null), format('%s'::varchar), public.format('%s'), \
                 format(fmt => '%s'), format('%s') over (), formats('%s'), \"FORMAT\"('%s')"
            )
            .is_empty()
        );
    }
}

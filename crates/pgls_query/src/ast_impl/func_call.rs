use crate::{
    FormatString, NodeEnum, QualifiedName,
    protobuf::{CoercionForm, FuncCall, Node},
};

impl FuncCall {
    /// The format string of a call of Postgres' `format()`, like `'%s = %L'` in
    /// `format('%s = %L', k, v)`, if it is a string literal, also one cast to `text`, with a
    /// `COLLATE`, or a concatenation of such literals with `||`, like `'%s ' || '%L'`. Calls
    /// with named arguments or aggregate clauses have none: Postgres rejects them before it runs
    /// `format()`.
    ///
    /// An unqualified `format` is the built-in function, since `pg_catalog` comes first on the
    /// search path, unless the catalog has a `format` function in another schema that the
    /// arguments match better. The same holds for an unqualified `||`, which concatenates the
    /// two strings as `text`. Callers check that.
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
        FormatString::of(self.args.first()?)
    }

    /// The arguments of a call of a built-in function whose result has their strings in it as
    /// they are, maybe in upper or lower case: `upper`, `lower`, `concat` and `concat_ws`. Like
    /// for [`Self::format_string`], an unqualified name is taken to be the built-in function.
    /// `None` for other calls, and for calls with aggregate clauses, which Postgres rejects.
    pub fn string_arguments(&self) -> Option<&[Node]> {
        let name = QualifiedName::of(&self.funcname)?.builtin()?;
        (matches!(name, "upper" | "lower" | "concat" | "concat_ws")
            && self.funcformat() == CoercionForm::CoerceExplicitCall
            && !self.agg_star
            && !self.agg_distinct
            && !self.agg_within_group
            && self.agg_filter.is_none()
            && self.over.is_none()
            && self.agg_order.is_empty())
        .then_some(self.args.as_slice())
    }

    /// The arguments after the format string of a call of `format()`, see
    /// [`Self::format_string`]. With `VARIADIC`, the elements of an `ARRAY[...]` of constants,
    /// which `format()` reads one by one; `None` for any other array, whose elements aren't
    /// known, or which may be one of several dimensions, like `ARRAY[tags]`.
    pub fn format_arguments(&self) -> Option<&[Node]> {
        if !self.func_variadic {
            return self.args.get(1..);
        }
        let [_, array] = self.args.as_slice() else {
            return None;
        };
        let NodeEnum::AArrayExpr(array) = array.node.as_ref()? else {
            return None;
        };
        array
            .elements
            .iter()
            .all(|element| matches!(element.node, Some(NodeEnum::AConst(_))))
            .then_some(array.elements.as_slice())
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
    fn concatenated_and_collated_format_strings() {
        assert_eq!(
            format_strings(
                "select format('%s' || ' %I', 1, 2), format(('a' || 'b'::text) || 'c' collate \"C\"), \
                 format('%s ' operator(pg_catalog.||) '%L', 1, 2), format('%s' collate \"C\", 1)"
            ),
            ["%s %I", "abc", "%s %L", "%s"]
        );
        assert!(
            format_strings(
                "select format('%s' || x, 1), format('%s' || 1, 1), format('%s' operator(app.||) 'a'), \
                 format('%s' || 'a'::varchar), format(|| '%s')"
            )
            .is_empty()
        );
    }

    fn argument_counts(sql: &str) -> Vec<Option<usize>> {
        let root = crate::parse(sql).unwrap().into_root().unwrap();
        root.iter()
            .filter_map(|node| match node {
                NodeRef::FuncCall(call) if call.format_string().is_some() => {
                    Some(call.format_arguments().map(<[_]>::len))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn format_arguments() {
        assert_eq!(
            argument_counts(
                "select format('%s', 1, 2), format('%s'), format('%s', variadic array['a', null, 1]), \
                 format('%s', variadic array[x]), format('%s', variadic array[['a']]), \
                 format('%s', variadic '{a}'::text[]), format('%s', variadic x)"
            ),
            [Some(2), Some(0), Some(3), None, None, None, None]
        );
    }

    #[test]
    fn string_arguments() {
        let root = crate::parse(
            "select upper(a), pg_catalog.lower(b), concat(c, 1), concat_ws(',', d), app.upper(e), \
             initcap(f), upper(g) over (), lower(h order by h)",
        )
        .unwrap()
        .into_root()
        .unwrap();
        let counts: Vec<Option<usize>> = root
            .iter()
            .filter_map(|node| match node {
                NodeRef::FuncCall(call) => Some(call.string_arguments().map(<[_]>::len)),
                _ => None,
            })
            .collect();
        assert_eq!(
            counts,
            [Some(1), Some(1), Some(2), Some(2), None, None, None, None]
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

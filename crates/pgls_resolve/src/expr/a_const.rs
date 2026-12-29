use pgls_query::protobuf;

use crate::{resolver::Resolver, utils::named};
use pgls_catalog::typing::Type;

/// The type of a constant: int4 for integers, [`float_const_type`] for others, bool, bit, and
/// unknown for strings and `NULL`. Port of [`make_const`].
///
/// [`make_const`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_node.c#L347
pub(super) fn infer_a_const(
    r: &mut Resolver<'_>,
    n: &pgls_query::protobuf::AConst,
) -> Option<Type> {
    {
        use protobuf::a_const::Val;
        if n.isnull {
            return Some(Type::UnknownLiteral);
        }
        match n.val.as_ref()? {
            Val::Ival(_) => named(r, "int4"),
            Val::Fval(f) => named(r, float_const_type(&f.fval)),
            Val::Boolval(_) => named(r, "bool"),
            Val::Sval(_) => Some(Type::UnknownLiteral),
            Val::Bsval(_) => named(r, "bit"),
        }
    }
}

/// The type of a `T_Float` constant, which is also an integer too large for `Ival`. Port of
/// [`make_const`]: integers become int4 if they fit (only `-2147483648` does, after
/// `doNegate`), int8 if they fit that, and numeric otherwise.
///
/// [`make_const`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/parse_node.c#L347
fn float_const_type(text: &str) -> &'static str {
    match parse_integer(text) {
        Some(value) if i32::try_from(value).is_ok() => "int4",
        Some(_) => "int8",
        None => "numeric",
    }
}

/// Port of [`pg_strtoint64_safe`]: decimal, `0x`, `0o` and `0b` integers with underscores
/// between digits and after the prefix.
///
/// [`pg_strtoint64_safe`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/numutils.c#L650
fn parse_integer(text: &str) -> Option<i64> {
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text.strip_prefix('+').unwrap_or(text)),
    };
    let radix = match digits.get(..2) {
        Some("0x" | "0X") => 16,
        Some("0o" | "0O") => 8,
        Some("0b" | "0B") => 2,
        _ => 10,
    };
    let digits = match digits.get(2..) {
        Some(digits) if radix != 10 => digits.strip_prefix('_').unwrap_or(digits),
        _ => digits,
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    i64::from_str_radix(&format!("{sign}{}", digits.replace('_', "")), radix).ok()
}

#[cfg(test)]
mod tests {
    use super::float_const_type;

    /// The types that Postgres 18 gives them.
    #[test]
    fn integers_with_a_radix_and_underscores() {
        for (constant, expected) in [
            ("0xFFFFFFFF", "int8"),
            ("0x_FFFFFFFF", "int8"),
            ("0b_1_0", "int4"),
            ("0o_7777777777777", "int8"),
            ("9_999_999_999", "int8"),
            ("0x_FFFFFFFFFFFFFFFFF", "numeric"),
            ("1.5", "numeric"),
            ("1_000.5", "numeric"),
        ] {
            assert_eq!(float_const_type(constant), expected, "{constant}");
        }
    }
}

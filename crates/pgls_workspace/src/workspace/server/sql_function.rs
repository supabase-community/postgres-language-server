use pgls_query_ext::function_body::Language;

/// Puts the formatted body into `CREATE FUNCTION ... AS '<body>'` for a `LANGUAGE sql` function.
///
/// A reformatted body goes on lines of its own between the quotes. A body that formatting leaves
/// alone keeps the layout it was written with. Returns true when the body was replaced.
pub(super) fn set_formatted_sql_fn_body(ast: &mut pgls_query::NodeEnum, formatted: &str) -> bool {
    let Some(body) = sql_fn_body_mut(ast) else {
        return false;
    };

    if body.trim() == formatted.trim() {
        return false;
    }

    *body = format!("\n{formatted}\n");
    true
}

fn sql_fn_body_mut(ast: &mut pgls_query::NodeEnum) -> Option<&mut String> {
    let pgls_query::NodeEnum::CreateFunctionStmt(create_fn) = ast else {
        return None;
    };

    // The statements of a `BEGIN ATOMIC` or `RETURN` body are in the tree, not in a string. The
    // parser accepts an `AS` string next to such a body, which only execution rejects.
    if Language::of(create_fn) != Some(Language::Sql) || create_fn.sql_body.is_some() {
        return None;
    }

    create_fn.option_value_mut("as")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_sql_function_body() {
        let input = "CREATE FUNCTION add(a integer, b integer) RETURNS integer
    AS 'SELECT $1+$2;'
    LANGUAGE SQL
    IMMUTABLE;";

        let mut ast = pgls_query::parse(input).unwrap().into_root().unwrap();

        assert!(set_formatted_sql_fn_body(&mut ast, "select $1 + $2;"));

        let create_fn = match &ast {
            pgls_query::NodeEnum::CreateFunctionStmt(stmt) => stmt,
            _ => panic!("Expected CreateFunctionStmt"),
        };

        let body = create_fn.option_value("as");
        assert_eq!(body, Some("\nselect $1 + $2;\n"));
    }

    #[test]
    fn an_unchanged_sql_function_body_keeps_its_layout() {
        let input = "CREATE FUNCTION one() RETURNS integer AS $$\n  select 1;\n$$ LANGUAGE SQL;";

        let mut ast = pgls_query::parse(input).unwrap().into_root().unwrap();

        assert!(!set_formatted_sql_fn_body(&mut ast, "select 1;"));
    }
}

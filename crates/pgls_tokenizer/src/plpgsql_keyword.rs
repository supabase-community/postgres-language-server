include!(concat!(env!("OUT_DIR"), "/plpgsql_keywords.rs"));

impl PlpgsqlKeyword {
    /// The keyword `name`, `None` if it's no PL/pgSQL keyword. Like `ScanKeywordLookup`, the
    /// lookup ignores ASCII case: `Elsif` and `ELSEIF` are [`PlpgsqlKeyword::Elsif`]. A quoted
    /// name is never a keyword, so pass only unquoted ones.
    ///
    /// PL/pgSQL's scanner always reads a reserved keyword as the keyword, also where a variable
    /// has its name. An unreserved one it reads as a name before a `.`, and where a variable has
    /// its name, see [`plpgsql_yylex`].
    ///
    /// [`plpgsql_yylex`]: https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_scanner.c#L160
    pub fn of(name: &str) -> Option<PlpgsqlKeyword> {
        let lowercase = || name.bytes().map(|byte| byte.to_ascii_lowercase());
        let index = PlpgsqlKeyword::ALL
            .binary_search_by(|(keyword, _)| keyword.bytes().cmp(lowercase()))
            .ok()?;
        PlpgsqlKeyword::ALL.get(index).map(|(_, keyword)| *keyword)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_are_found_by_their_name_in_any_case() {
        assert_eq!(PlpgsqlKeyword::ALL.first().map(|k| k.0), Some("absolute"));
        assert_eq!(PlpgsqlKeyword::of("begin"), Some(PlpgsqlKeyword::Begin));
        assert_eq!(PlpgsqlKeyword::of("BeGiN"), Some(PlpgsqlKeyword::Begin));
        assert_eq!(PlpgsqlKeyword::of("elsif"), Some(PlpgsqlKeyword::Elsif));
        assert_eq!(PlpgsqlKeyword::of("ELSEIF"), Some(PlpgsqlKeyword::Elsif));
        assert_eq!(
            PlpgsqlKeyword::of("pg_exception_context"),
            Some(PlpgsqlKeyword::PgExceptionContext)
        );
        assert_eq!(PlpgsqlKeyword::of("warning"), Some(PlpgsqlKeyword::Warning));
        assert!(PlpgsqlKeyword::Begin.is_reserved());
        assert!(PlpgsqlKeyword::Into.is_reserved());
        assert!(!PlpgsqlKeyword::Return.is_reserved());
        assert!(!PlpgsqlKeyword::Elsif.is_reserved());
        // SQL keywords that PL/pgSQL doesn't have, and names.
        assert_eq!(PlpgsqlKeyword::of("select"), None);
        assert_eq!(PlpgsqlKeyword::of("users"), None);
        assert_eq!(PlpgsqlKeyword::of("\"begin\""), None);
        assert_eq!(PlpgsqlKeyword::of(""), None);
    }
}

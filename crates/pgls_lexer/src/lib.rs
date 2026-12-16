mod codegen;
mod lexed;
mod lexer;
mod params;
#[cfg(feature = "testing")]
mod testing;

pub use crate::codegen::syntax_kind::SyntaxKind;
pub use crate::lexed::{LexDiagnostic, Lexed};
pub use crate::lexer::{Lexer, LexerState};
pub use crate::params::{
    NamedParameterConversion, convert_to_positional_params,
    convert_to_positional_params_with_metadata,
};
#[cfg(feature = "testing")]
pub use crate::testing::Uncompared;
pub use pgls_tokenizer::{KeywordCategory, PlpgsqlKeyword};

#[cfg(test)]
mod tests {
    use super::*;
    use pgls_text_size::TextRange;

    #[test]
    fn test_basic_lexing() {
        let input = "SELECT * FROM users WHERE id = 1;";
        let lexed = Lexer::file(input).lex();

        // Check we have tokens
        assert!(!lexed.is_empty());

        // Iterate over tokens and collect identifiers
        let mut identifiers = Vec::new();
        for (idx, kind) in lexed.tokens().enumerate() {
            if kind == SyntaxKind::IDENT {
                identifiers.push((lexed.text(idx), lexed.range(idx)));
            }
        }

        // Should find at least "users" and "id" as identifiers
        assert!(identifiers.len() >= 2);
    }

    #[test]
    fn test_lexing_with_errors() {
        let input = "SELECT 'unterminated string";
        let lexed = Lexer::file(input).lex();

        // Should have tokens
        assert!(!lexed.is_empty());

        // Should have an error for unterminated string
        let errors = lexed.errors();
        assert!(!errors.is_empty());
        // Check the error message exists
        assert!(!errors[0].message.to_string().is_empty());
    }

    #[test]
    fn test_lexing_string_params_with_errors() {
        let input = "SELECT :'unterminated string";
        let lexed = Lexer::file(input).lex();

        // Should have tokens
        assert!(!lexed.is_empty());

        // Should have an error for unterminated string
        let errors = lexed.errors();
        assert!(!errors.is_empty());
        // Check the error message exists
        assert!(!errors[0].message.to_string().is_empty());
    }

    #[test]
    fn test_lexing_identifier_params_with_errors() {
        let input = "SELECT :\"unterminated string";
        let lexed = Lexer::file(input).lex();

        // Should have tokens
        assert!(!lexed.is_empty());

        // Should have an error for unterminated string
        let errors = lexed.errors();
        assert!(!errors.is_empty());
        // Check the error message exists
        assert!(!errors[0].message.to_string().is_empty());
    }

    #[test]
    fn test_token_ranges() {
        let input = "SELECT id";
        let lexed = Lexer::file(input).lex();

        // First token should be a keyword (SELECT gets parsed as a keyword)
        let _first_kind = lexed.kind(0);
        assert_eq!(u32::from(lexed.range(0).start()), 0);
        assert_eq!(u32::from(lexed.range(0).end()), 6);
        assert_eq!(lexed.text(0), "SELECT");

        // Find the id token
        for (idx, kind) in lexed.tokens().enumerate() {
            if kind == SyntaxKind::IDENT && lexed.text(idx) == "id" {
                assert_eq!(u32::from(lexed.range(idx).start()), 7);
                assert_eq!(u32::from(lexed.range(idx).end()), 9);
            }
        }
    }

    #[test]
    fn eof_and_past_the_last_token() {
        let lexed = Lexer::file("SELECT").lex();
        let eof = lexed.len() - 1;
        assert_eq!(lexed.kind(eof), SyntaxKind::EOF);
        assert_eq!(lexed.text(eof), "");
        assert_eq!(lexed.range(eof), TextRange::empty(6.into()));
        assert_eq!(lexed.kind(eof + 1), SyntaxKind::EOF);
        assert_eq!(lexed.text(eof + 1), "");
        assert_eq!(lexed.range(eof + 1), TextRange::empty(6.into()));
    }

    #[test]
    fn descriptions_name_tokens_for_messages() {
        for (kind, description) in [
            (SyntaxKind::AS_KW, "\"AS\""),
            (SyntaxKind::L_PAREN, "\"(\""),
            (SyntaxKind::BACKSLASH, "\"\\\""),
            (SyntaxKind::IDENT, "an identifier"),
            (SyntaxKind::EOF, "the end of the input"),
        ] {
            assert_eq!(kind.description(), description, "{kind:?}");
        }
    }

    #[test]
    fn test_empty_input() {
        let input = "";
        let lexed = Lexer::file(input).lex();
        assert_eq!(lexed.len(), 1);
        assert_eq!(lexed.kind(0), SyntaxKind::EOF);
        assert!(!lexed.has_blank_line());
    }

    #[test]
    fn test_blank_line_detection() {
        assert!(!Lexer::file("SELECT 1\nSELECT 2").lex().has_blank_line());
        assert!(Lexer::file("SELECT 1\n\nSELECT 2").lex().has_blank_line());
    }

    #[test]
    fn test_whitespace_handling() {
        let input = "  SELECT  \n  id  ";
        let lexed = Lexer::file(input).lex();

        // Collect non-whitespace tokens
        let mut non_whitespace = Vec::new();
        for (idx, kind) in lexed.tokens().enumerate() {
            if !matches!(
                kind,
                SyntaxKind::SPACE | SyntaxKind::TAB | SyntaxKind::LINE_ENDING | SyntaxKind::EOF
            ) {
                non_whitespace.push(lexed.text(idx));
            }
        }

        assert_eq!(non_whitespace.len(), 2); // SELECT and id
    }

    /// The lexer cuts what the fuzz target `lexer_vs_scan` found into the tokens of Postgres'
    /// scanner: non-ASCII characters in identifiers, string constants continued across a line
    /// break, and `''` in bit and hex strings.
    #[test]
    fn tokens_are_the_scanners() {
        for sql in [
            "SELECT\u{6dd}1",
            "ΑΣ",
            "SELECT ΑΣ, aΑ1, $ΑΣ$x$ΑΣ$",
            "'foo'\n'bar'",
            "SELECT 'a' -- c\n\n  -- d\n\t'b'\r\n'c' AS x",
            "E'a'\n'b', U&'a'\n'b', b'1'\n'0', x'a'\n'b'",
            "'a' 'b', 'a'\n-- c",
            "b''''",
            "x'ab'''",
            "'it''s'",
            // operator runs
            "SELECT a<=b, a<>b, a!=b, f(x=>1, y:=2), a||b, a->>'k', a#>>'{k}', a!~~*b, a<->b",
            "SELECT 1=-1, 1*-1, a?-b, a@-b, 2+-+-3, -+1, @ -1, @@ x, a</**/>b, a*/*c*/b",
            "SELECT a=--c\nb, a+/*c*/b, 2**/*c*/3",
            // nested block comments
            "/* /* */ */ SELECT /**/ 1 /*/**/*/ /* a /*/ b */ */",
        ] {
            assert_eq!(
                Lexer::file(sql).lex().scanner_difference(),
                Ok(None),
                "{sql:?}"
            );
        }
    }

    /// The data rows after `COPY … FROM STDIN` are one token, up to a line that is exactly `\.`,
    /// and aren't lexed as SQL. Without a `\.`, they stay SQL.
    #[test]
    fn copy_data() {
        for (sql, data) in [
            // pg_dump: tabs, `\N` and backslashes, and a row that looks like SQL
            (
                "COPY public.actor (actor_id, name) FROM stdin;\n1\tPENELOPE\t\\N\ta\\\\b\n2\tselect 1;\tx\n\\.\n\nSELECT 1;",
                vec!["1\tPENELOPE\t\\N\ta\\\\b\n2\tselect 1;\tx\n\\."],
            ),
            // no `\.`, or one at the end of the text
            ("copy t from STDIN;\n1\n'2\n", vec![]),
            (
                "copy t from stdin;\nselect 1;\ncopy u from stdin;\n1\n",
                vec![],
            ),
            ("copy t from STDIN;\n1\n\\.", vec!["1\n\\."]),
            // two blocks in a row, with options, and `\.` inside a row
            (
                "copy a from stdin;\n1\n\\.\ncopy b (x) from stdin with (format csv); -- c\n2 \\.\n\\.\r\nselect 1;",
                vec!["1\n\\.", "2 \\.\n\\."],
            ),
            ("copy t from stdin;\r\n1\r\n\\.\r\n", vec!["1\r\n\\."]),
            ("\\copy t (a) from stdin with csv\n1\n\\.\n", vec!["1\n\\."]),
            ("copy t from stdin; select 1;\n1\n\\.\n", vec!["1\n\\."]),
            ("copy t from stdin;\n", vec![]),
            // no data
            ("copy t to stdout;\n1\n", vec![]),
            ("copy (select 1 from stdin) to stdout;\n1\n", vec![]),
            ("copy t from 'f';\n1\n", vec![]),
            ("copy \"t\" from \"stdin\";\n1\n", vec![]),
            ("\\copy t from pstdin\n1\n", vec![]),
            ("\\copyright\nselect 1 from stdin;\n1\n", vec![]),
            ("select 1; copy t from stdin\n1\n", vec![]),
            // A `;` in a `BEGIN … END` block of a function or procedure doesn't end it for psql,
            // so a COPY in one is no statement start, unless the BEGIN is in parentheses.
            (
                "create function f() begin atomic select 1; copy t from stdin;\n1\n\\.\nend;",
                vec![],
            ),
            (
                "create or replace procedure p() begin atomic select case when x then 1 end;\ncopy t from stdin;\n1\n\\.\nend;",
                vec![],
            ),
            (
                "create function begin() return 1; copy t from stdin;\n1\n\\.\n",
                vec![],
            ),
            (
                "create function f() begin atomic select 1; end; copy t from stdin;\n1\n\\.\n",
                vec!["1\n\\."],
            ),
            (
                "create function f(begin int) return 1; copy t from stdin;\n1\n\\.\n",
                vec!["1\n\\."],
            ),
            ("begin; copy t from stdin;\n1\n\\.\n", vec!["1\n\\."]),
            (
                "create table f (a int) begin; copy t from stdin;\n1\n\\.\n",
                vec!["1\n\\."],
            ),
        ] {
            let lexed = Lexer::file(sql).lex();
            let found: Vec<_> = (0..lexed.len())
                .filter(|&idx| lexed.kind(idx) == SyntaxKind::COPY_DATA)
                .map(|idx| lexed.text(idx))
                .collect();
            assert_eq!(found, data, "{sql:?}");
        }
    }

    /// The `;` in a `BEGIN … END` block of a function or procedure, `CASE … END` in it included,
    /// don't end psql's statement; the one after the block does.
    #[test]
    fn block_semicolons() {
        let sql = "create function f() begin atomic select 1; select case when x then 1 end; end; \
                   select 2; create function g() return 1; begin;";
        let semicolons: Vec<_> = sql.match_indices(';').map(|(at, _)| at).collect();
        let lexed = Lexer::file(sql).lex();
        assert_eq!(
            lexed
                .block_semicolons()
                .map(usize::from)
                .collect::<Vec<_>>(),
            semicolons[..2]
        );
        assert!(!lexed.end_state().in_block());
        assert!(
            Lexer::file("create function f() begin atomic")
                .lex()
                .end_state()
                .in_block()
        );
        assert!(Lexer::may_open_block("x BeGiN"));
        assert!(!Lexer::may_open_block("beg in"));
    }

    /// The scanner reads meta-commands, psql variables and COPY data as SQL, so a text with them
    /// isn't compared, and neither is a text the scanner rejects.
    #[test]
    fn psql_input_and_rejected_text_are_not_compared_with_the_scanner() {
        for (sql, uncompared) in [
            ("select 1 \\gset\n\\echo 'a'", Uncompared::MetaCommand),
            ("select :a$b, :1.5, :'v'\n'w'", Uncompared::PsqlVariable),
            ("copy t from stdin;\n1\t'a\n\\.\n", Uncompared::CopyData),
            ("select 'a", Uncompared::Rejected),
        ] {
            assert_eq!(
                Lexer::file(sql).lex().scanner_difference(),
                Err(uncompared),
                "{sql:?}"
            );
        }
    }

    /// The scanner reads a text up to its first NUL, so that is what's compared: what comes after
    /// it doesn't make the text uncompared, and what comes before it still does.
    #[test]
    fn text_with_a_nul_is_compared_up_to_it() {
        for sql in ["select 1\0 :a \\gset", "\0select", "select 'a', b\0'"] {
            assert_eq!(
                Lexer::file(sql).lex().scanner_difference(),
                Ok(None),
                "{sql:?}"
            );
        }
        assert_eq!(
            Lexer::file("select :a\0").lex().scanner_difference(),
            Err(Uncompared::PsqlVariable)
        );
    }

    /// A name that runs into a quote or a `#` is a name and what follows, as in Postgres, not a
    /// string with an unknown prefix: `bigint'1'` is the type `bigint` and the string `'1'`.
    #[test]
    fn name_before_a_quote_is_no_error() {
        for sql in [
            "select bigint'1', uuid'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', bool'true'",
            "select xml'<a/>', e\"a\", U'a', ee'', x#y",
        ] {
            let lexed = Lexer::file(sql).lex();
            assert_eq!(lexed.errors(), vec![], "{sql:?}");
            assert_eq!(lexed.scanner_difference(), Ok(None), "{sql:?}");
        }
    }

    /// The `N` of a national character string `N'…'` is the keyword `NCHAR`, and the string is a
    /// token of its own, as in Postgres' scanner, also after the prefix of a named parameter,
    /// which the scanner reads as an operator. Found by `lexer_vs_scan` with `n'x'`.
    #[test]
    fn national_string_prefix_is_nchar() {
        let lexed = Lexer::file("n'x'").lex();
        assert_eq!(lexed.kind(0), SyntaxKind::NCHAR_KW);
        assert_eq!(lexed.text(0), "n");
        assert_eq!(lexed.kind(1), SyntaxKind::STRING);
        assert_eq!(lexed.text(1), "'x'");
        for sql in [
            "n'x'",
            "select N'x', n'', n'a'\n'b', n 'x', nn'x', an'x', n",
            "select $n'x', @n'x'",
        ] {
            assert_eq!(
                Lexer::file(sql).lex().scanner_difference(),
                Ok(None),
                "{sql:?}"
            );
        }
    }

    /// The tokens of a text from each of its tokens on are those of a lex of the rest of the text
    /// on its own: the splitter reuses them when it splits the rest of a range again.
    #[test]
    fn suffix_is_a_lex_of_the_rest() {
        for sql in [
            "select N'x', n'', n'a'\n'b', nn'x', U&'d\\0061t' UESCAPE '!', e'\\'', b'1', x'f'",
            "select $$a$$, $q$ b $q$, $1, @@a, @a, :a, :'v', :\"w\", :{?x}, a::int, x := 1",
            "select 1 -- c\n/* d /* e */ */ from t\n\n\nwhere a <> -1 and b !~~* 'x' || -2.5e-3",
            "copy t from stdin;\n1\t2\n\\.\nselect 1 from stdin; \\copy t from stdin\n1\n\\.\n",
            "select 1 \\gset\n\\echo 'a'\nselect 'unterminated\n\n\"also /* and $$ never",
            "create function f() returns int language plpgsql as $f$ begin return 1; end $f$;\r\n\r\n",
            "\tselect 1.2.3, 1..2, .5, 0x1g, 1e, 1_000; select\u{b}\u{c} ` ? # ~",
        ] {
            let lexed = Lexer::without_copy_data(sql).lex();
            for idx in 0..lexed.len() {
                let from = lexed.range(idx).start();
                let suffix = lexed.suffix(from).unwrap();
                let rest = Lexer::without_copy_data(&sql[usize::from(from)..]).lex();
                assert!(suffix.same_tokens(&rest), "{sql:?} from {from:?}");
            }
        }
        // No token starts in the middle of one.
        let lexed = Lexer::without_copy_data("select 1").lex();
        assert!(lexed.suffix(1.into()).is_none());
    }

    /// A lex of the rest of a text from the state the lex of the text before it ends in has the
    /// tokens of the whole lex, COPY data included, unless that lex missed the end of COPY data
    /// in the rest.
    #[test]
    fn with_state_lexes_the_rest() {
        for sql in [
            "copy t from stdin;\n1\t2\n\\.\nselect 1 from stdin; \\copy t from stdin\n1\n\\.\n",
            "copy t (a, b) from stdin; select (1;\nx\n\\.\ncopy u from stdout\n;\ny\n\\.\r\nselect 2;",
            "select (1; copy t from stdin;\n\\set x 1\n) copy t from stdin;\nz\n\\.\n",
            "copy t from stdin\nselect 1\nselect 2;\nx\n\\.\n",
            "create function f() begin atomic select 1; copy t from stdin;\n1\n\\.\nend; copy u from stdin;\n2\n\\.\n",
        ] {
            let lexed = Lexer::file(sql).lex();
            for idx in 0..lexed.len() {
                let from = usize::from(lexed.range(idx).start());
                let before = Lexer::file(&sql[..from]).lex().end_state();
                if before.copy_end_missing() && sql[from..].contains("\\.") {
                    continue;
                }
                let rest = Lexer::file(&sql[from..]).with_state(before).lex();
                for (offset, rest_idx) in (idx..lexed.len()).zip(0..) {
                    assert_eq!(
                        rest.kind(rest_idx),
                        lexed.kind(offset),
                        "{sql:?} from {from}"
                    );
                    assert_eq!(
                        usize::from(rest.range(rest_idx).start()) + from,
                        usize::from(lexed.range(offset).start()),
                        "{sql:?} from {from}"
                    );
                }
            }
        }
    }

    #[test]
    fn has_copy_end_finds_a_line_that_is_backslash_dot() {
        for (text, has) in [
            ("\\.", true),
            ("1\n\\.\nselect 1;", true),
            ("1\r\n\\.\r\n", true),
            ("select '\\.';\n\\.x\n \\.\n", false),
            ("x\\.\n", false),
            ("", false),
        ] {
            assert_eq!(Lexer::has_copy_end(text), has, "{text:?}");
        }
    }

    /// Two states lex a text alike up to where they're the same again: after a meta-command,
    /// unless COPY data runs over it.
    #[test]
    fn lexes_alike_up_to_the_same_state() {
        let fresh = Lexer::file("").lex().end_state();
        let in_parens = Lexer::file("select (").lex().end_state();
        assert_ne!(fresh, in_parens);
        for (text, alike) in [
            ("1;\n\\set x 1\ncopy t from stdin;\n1\n\\.\n", Some(true)),
            ("1;\ncopy t from stdin;\n1\n\\.\n", Some(false)),
            ("1;\ncopy t from stdin;\n\\set x 1\n\\.\n", Some(false)),
            ("1;\nselect 2;\n", Some(true)),
        ] {
            assert_eq!(fresh.lexes_alike(in_parens, text, 1024), alike, "{text:?}");
        }
        let long = format!("{}\\set x 1\n", "select 1;\n".repeat(100));
        assert_eq!(fresh.lexes_alike(in_parens, &long, 100), None);
        // The same tokens, but the `;` ends the statement only for the fresh lexer.
        let in_block = Lexer::file("create function f() begin atomic")
            .lex()
            .end_state();
        assert_eq!(
            fresh.lexes_alike(in_block, "select 1;\nend;\n", 1024),
            Some(false)
        );
    }

    /// A lex up to an offset has the tokens of the whole lex that start before it, whole, and
    /// ends where the next one starts.
    #[test]
    fn up_to_is_a_prefix_of_the_lex() {
        for sql in [
            "select N'x', n'', n'a'\n'b', nn'x', U&'d\\0061t' UESCAPE '!', e'\\'', b'1', x'f'",
            "select $$a$$, $q$ b $q$, $1, @@a, @a, :a, :'v', :\"w\", :{?x}, a::int, x := 1",
            "select 1 -- c\n/* d /* e */ */ from t\n\n\nwhere a <> -1 and b !~~* 'x' || -2.5e-3",
            "select 'a'\n  'b' from t; select 1e+5, 1.e, 1..2",
            "select 1 \\gset\n\\echo 'a'\nselect 'unterminated\n\n\"also /* and $$ never",
            "copy t from stdin;\n1\t2\n\\.\nselect 1;\n",
        ] {
            let lexed = Lexer::without_copy_data(sql).lex();
            for end in 0..=sql.len() + 1 {
                let prefix = Lexer::without_copy_data(sql).up_to(end).lex();
                let tokens = prefix.len() - 1;
                for idx in 0..tokens {
                    assert_eq!(prefix.kind(idx), lexed.kind(idx), "{sql:?} up to {end}");
                    assert_eq!(prefix.range(idx), lexed.range(idx), "{sql:?} up to {end}");
                }
                assert_eq!(prefix.kind(tokens), SyntaxKind::EOF);
                assert_eq!(
                    prefix.range(tokens).start(),
                    lexed.range(tokens).start(),
                    "{sql:?} up to {end}"
                );
                assert!(
                    usize::from(lexed.range(tokens).start()) >= end.min(sql.len()),
                    "{sql:?} up to {end}"
                );
            }
        }
    }

    #[test]
    fn finds_lex_errors() {
        // Test with unterminated block comment
        let input = "/* unterminated comment";
        let lexed = Lexer::file(input).lex();
        let errors = lexed.errors();

        // Should have error for unterminated block comment
        assert!(!errors.is_empty());
        assert!(errors[0].message.to_string().contains("Missing trailing"));
        assert!(errors[0].span.start() < errors[0].span.end());

        // Test with unterminated string
        let input2 = "SELECT 'unterminated string";
        let lexed2 = Lexer::file(input2).lex();
        let errors2 = lexed2.errors();

        // Should have error for unterminated string
        assert!(!errors2.is_empty());
        assert!(errors2[0].message.to_string().contains("Missing trailing"));
    }
}

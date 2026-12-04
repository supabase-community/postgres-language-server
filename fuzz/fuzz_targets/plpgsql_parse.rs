//! libpg_query's PL/pgSQL parser on any function body, as the body of a `DO` block and of a
//! `CREATE FUNCTION` statement in a dollar quote whose tag the body doesn't contain. Neither the
//! parser nor the walks over its tree panic (AddressSanitizer covers the C code), and on a body
//! that parses:
//!
//! - `statements()` and `expressions()` visit at most `NODES_MAX` nodes, and the
//!   `dynamic_query()` of a statement is one of its `expressions()`;
//! - every statement and variable is on a line of the body, counted from the line of the opening
//!   tag, or on line 0 if PL/pgSQL added it;
//! - the body still parses, with its statements on the same lines, after a space is added at the
//!   end of a line picked from its bytes.
//!
//! The inputs that an oracle skips are counted (`Skips`).

#![no_main]

use libfuzzer_sys::fuzz_target;
use pgls_fuzz::{Skip, Skips};
use pgls_query::protobuf::PLpgSqlFunction;

/// Longer inputs mostly cost time; PL/pgSQL's grammar is local.
const INPUT_LEN_MAX: usize = 3000;

/// The most statements and expressions a parsed body may have. Each of them takes at least a
/// byte of the body, except for a few that PL/pgSQL adds, like a `RETURN` at the end.
const NODES_MAX: usize = INPUT_LEN_MAX + 16;

static TAG_IN_INPUT: Skip = Skip::new("every dollar tag tried would end the body early");
static PARSE_ERROR: Skip = Skip::new("a DO block or a function with the body doesn't parse");
static SKIPS: Skips = Skips::new("plpgsql_parse", &[&TAG_IN_INPUT, &PARSE_ERROR]);

fuzz_target!(init: SKIPS.print_at_exit(), |data: &[u8]| {
    let Ok(body) = std::str::from_utf8(data) else {
        return;
    };
    if body.len() > INPUT_LEN_MAX || body.contains('\0') {
        return;
    }
    let Some(tag) = Body::tag(body) else {
        TAG_IN_INPUT.count();
        return;
    };
    // A space at the end of a line picked from the bytes of the input, or at its end.
    let hash = body.bytes().fold(0u64, |hash, byte| {
        hash.wrapping_mul(0x100_0000_01b3) ^ u64::from(byte)
    });
    let line_ends = body.match_indices('\n').map(|(offset, _)| offset);
    let line_end = line_ends
        .chain([body.len()])
        .nth((hash % (body.matches('\n').count() as u64 + 1)) as usize)
        .unwrap_or(body.len());
    // A space is no part of a tag, so the tag quotes this body too.
    let spaced = format!("{} {}", &body[..line_end], &body[line_end..]);
    let spaced = Body { text: &spaced, tag };
    let body = Body { text: body, tag };
    for wrapper in [Wrapper::Do, Wrapper::Function] {
        let Some(lines) = body.check(wrapper) else {
            PARSE_ERROR.count();
            continue;
        };
        assert_eq!(
            spaced.check(wrapper).as_ref(),
            Some(&lines),
            "plpgsql_parse: a space at the end of line {} changes the parse of the {wrapper:?}\ninput: {:?}",
            body.text[..line_end].matches('\n').count() + 1,
            body.text,
        );
    }
});

/// A body and the dollar tag that quotes it.
struct Body<'a> {
    text: &'a str,
    tag: &'static str,
}

impl Body<'_> {
    /// The first of a few dollar tags that `text` doesn't contain, and that `text` doesn't end
    /// with the start of: in `$t` before `$t$`, Postgres' lexer reads `$t$` from the body.
    fn tag(text: &str) -> Option<&'static str> {
        ["$t$", "$u$", "$v$", "$body$"]
            .into_iter()
            .find(|tag| format!("{text}{tag}").find(tag) == Some(text.len()))
    }

    /// Parses the body in `wrapper` and checks its tree. The lines of its statements, `None` if
    /// it doesn't parse.
    fn check(&self, wrapper: Wrapper) -> Option<Vec<i32>> {
        let Body { text, tag } = self;
        let sql = match wrapper {
            Wrapper::Do => format!("DO {tag}{text}{tag}"),
            Wrapper::Function => {
                format!("CREATE FUNCTION f() RETURNS void LANGUAGE plpgsql AS {tag}{text}{tag}")
            }
        };
        let parsed = match pgls_query::parse_plpgsql(&sql) {
            Ok(parsed) => parsed,
            Err(error) => {
                // Any message is classified.
                error.is_false_positive_without_catalog();
                return None;
            }
        };
        let [function] = parsed.functions() else {
            panic!(
                "plpgsql_parse: a {wrapper:?} has {} functions\ninput: {text:?}",
                parsed.functions().len()
            );
        };
        Some(self.check_function(function, wrapper))
    }

    /// Checks the walks and the lines of a parsed function; returns the lines of its statements.
    fn check_function(&self, function: &PLpgSqlFunction, wrapper: Wrapper) -> Vec<i32> {
        let text = self.text;
        let nodes = function
            .statements()
            .take(NODES_MAX + 1)
            .count()
            .saturating_add(function.expressions().take(NODES_MAX + 1).count());
        assert!(
            nodes <= NODES_MAX,
            "plpgsql_parse: the {wrapper:?} has more than {NODES_MAX} statements and expressions\ninput: {text:?}"
        );
        // The opening tag is on line 1.
        let lines = text.matches('\n').count() + 1;
        let on_a_line = |lineno: i32| usize::try_from(lineno).is_ok_and(|lineno| lineno <= lines);
        for datum in &function.datums {
            let lineno = datum.lineno();
            assert!(
                lineno.is_none_or(on_a_line),
                "plpgsql_parse: a variable of the {wrapper:?} is on line {lineno:?} of {lines}\n{datum:?}\ninput: {text:?}"
            );
        }
        let mut statement_lines = Vec::new();
        for stmt in function.statements() {
            if let Some(dynamic) = stmt.dynamic_query() {
                assert!(
                    stmt.expressions()
                        .iter()
                        .any(|expr| std::ptr::eq(*expr, dynamic)),
                    "plpgsql_parse: the dynamic query of a statement of the {wrapper:?} isn't one of its expressions\n{stmt:?}\ninput: {text:?}"
                );
            }
            let lineno = stmt.lineno();
            assert!(
                lineno.is_some_and(on_a_line),
                "plpgsql_parse: a statement of the {wrapper:?} is on line {lineno:?} of {lines}\n{stmt:?}\ninput: {text:?}"
            );
            statement_lines.extend(lineno);
        }
        statement_lines
    }
}

/// The statement a body is parsed in.
#[derive(Debug, Clone, Copy)]
enum Wrapper {
    Do,
    Function,
}

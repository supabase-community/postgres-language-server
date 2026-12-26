use std::ffi::{CStr, CString};

use crate::NodeEnum;
use crate::bindings::*;
use crate::error::*;
use crate::protobuf;

use prost::Message;

/// Parses the given SQL statement into the given abstract syntax tree.
///
/// # Example
///
/// ```rust
/// use pgls_query::parse;
///
/// let result = parse("SELECT * FROM contacts");
/// assert!(result.is_ok());
/// let result = result.unwrap();
/// assert_eq!(result.protobuf.stmts.len(), 1);
/// ```
pub fn parse(statement: &str) -> Result<ParseResult> {
    let input = CString::new(statement)?;
    let result = unsafe { pg_query_parse_protobuf(input.as_ptr()) };
    let parse_result = if !result.error.is_null() {
        let message = unsafe { CStr::from_ptr((*result.error).message) }
            .to_string_lossy()
            .to_string();
        Err(Error::too_deep(&message).unwrap_or(Error::Parse(message)))
    } else {
        let data = unsafe {
            std::slice::from_raw_parts(result.parse_tree.data as *const u8, result.parse_tree.len)
        };
        let stderr = unsafe { CStr::from_ptr(result.stderr_buffer) }
            .to_string_lossy()
            .to_string();
        protobuf::ParseResult::decode(data)
            .map_err(Error::from)
            .map(|result| ParseResult::new(result, stderr))
    };
    unsafe { pg_query_free_protobuf_parse_result(result) };
    parse_result
}

/// The message of the error that the parser raises on `statement` and where its cursor points,
/// as a byte offset into `statement`: the start of the token it rejects, or the end for an error
/// at the end of the input ([`scanner_yyerror`]). `None` if `statement` parses, or the error has
/// no position.
///
/// [`scanner_yyerror`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/parser/scan.l#L1222
pub fn syntax_error(statement: &str) -> Option<(String, usize)> {
    let input = CString::new(statement).ok()?;
    let result = unsafe { pg_query_parse_protobuf(input.as_ptr()) };
    let error = if result.error.is_null() {
        None
    } else {
        let message = unsafe { CStr::from_ptr((*result.error).message) }
            .to_string_lossy()
            .to_string();
        let cursorpos = unsafe { (*result.error).cursorpos };
        Some((message, cursorpos))
    };
    unsafe { pg_query_free_protobuf_parse_result(result) };
    let (message, cursorpos) = error?;
    // The cursor counts characters from 1.
    let chars = usize::try_from(cursorpos).ok()?.checked_sub(1)?;
    let offset = statement
        .char_indices()
        .map(|(offset, _)| offset)
        .chain([statement.len()])
        .nth(chars)?;
    Some((message, offset))
}

/// The result of parsing a SQL query
#[derive(Debug)]
pub struct ParseResult {
    /// The parsed protobuf result
    pub protobuf: protobuf::ParseResult,
    /// Warnings captured during parsing
    pub warnings: Vec<String>,
}

impl ParseResult {
    /// Create a new ParseResult
    pub fn new(protobuf: protobuf::ParseResult, stderr: String) -> Self {
        let warnings = stderr
            .lines()
            .filter_map(|l| {
                if l.starts_with("WARNING") {
                    Some(l.trim().into())
                } else {
                    None
                }
            })
            .collect();

        Self { protobuf, warnings }
    }

    pub fn deparse(&self) -> Result<String> {
        crate::deparse(&self.protobuf)
    }

    pub fn stmts(&self) -> Vec<&NodeEnum> {
        self.protobuf
            .stmts
            .iter()
            .filter_map(|s| s.stmt.as_ref().and_then(|s| s.node.as_ref()))
            .collect()
    }

    pub fn stmts_mut(&mut self) -> Vec<&mut NodeEnum> {
        self.protobuf
            .stmts
            .iter_mut()
            .filter_map(|s| s.stmt.as_mut().and_then(|s| s.node.as_mut()))
            .collect()
    }

    /// Returns a reference to the root node of the parse tree.
    ///
    /// Returns None if there is not exactly one statement in the parse result.
    pub fn root(&self) -> Option<&NodeEnum> {
        let [raw_stmt] = self.protobuf.stmts.as_slice() else {
            return None;
        };

        // Navigate: RawStmt -> Node -> NodeEnum
        raw_stmt.stmt.as_ref().and_then(|stmt| stmt.node.as_ref())
    }

    /// Consumes the ParseResult and returns the root node of the parse tree.
    ///
    /// Returns None if there is not exactly one statement in the parse result.
    /// This method avoids cloning by taking ownership of the ParseResult.
    pub fn into_root(self) -> Option<NodeEnum> {
        if self.protobuf.stmts.len() != 1 {
            return None;
        }

        // Extract the first (and only) statement by taking ownership
        let raw_stmt = self.protobuf.stmts.into_iter().next()?;

        // Navigate: RawStmt -> Node -> NodeEnum
        raw_stmt.stmt.and_then(|stmt| stmt.node)
    }

    /// Returns a mutable reference to the root node of the parse tree.
    ///
    /// Returns None if there is not exactly one statement in the parse result.
    pub fn root_mut(&mut self) -> Option<&mut NodeEnum> {
        let [raw_stmt] = self.protobuf.stmts.as_mut_slice() else {
            return None;
        };

        // Navigate: RawStmt -> Node -> NodeEnum
        raw_stmt.stmt.as_mut().and_then(|stmt| stmt.node.as_mut())
    }
}

#[cfg(test)]
mod tests {
    use crate::parse;

    /// The libpg_query 17 branch failed on a comment right after a token that the parser
    /// combines with the next one through lookahead.
    #[test]
    fn it_parses_comments_between_lookahead_tokens() {
        for sql in [
            "select U&\"d!0061t!+000061\" /* c */ UESCAPE '!' from t",
            "select U&\"d!0061t!+000061\" -- c\n UESCAPE '!' from t",
            "select U&'d!0061t!+000061' /* c */ UESCAPE '!'",
            "select 1 where 1 not /* c */ in (2)",
            "select 1 where 1 not /* c */ between 0 and 2",
            "select * from t order by a nulls /* c */ first",
            "select * from unnest(array[1]) with /* c */ ordinality",
        ] {
            assert!(parse(sql).is_ok(), "{sql}");
        }
    }

    #[test]
    fn it_parses_parameter_queries() {
        assert!(parse("select $0 + $1 + $2 + $3 + $4 + $5").is_ok());
    }

    /// Each term of `+` nests two messages deeper, so prost stops at about 50 terms.
    #[test]
    fn statements_nested_deeper_than_prost_decodes_are_too_deep() {
        assert!(parse(&format!("select 1{};", " + 1".repeat(40))).is_ok());
        let err = parse(&format!("select 1{};", " + 1".repeat(60))).unwrap_err();
        assert_eq!(err, crate::Error::TooDeep);
        assert!(err.is_too_deep());
        assert_eq!(
            err.to_string(),
            "The statement is valid as far as we know, but nested too deeply for us to read"
        );
    }

    /// libpg_query runs out of its stack, or of the depth of its encoder, before prost sees such
    /// a tree. On a thread with tokio's and rayon's default stack, which is smaller than those of
    /// the workspace.
    #[test]
    fn statements_nested_deeper_than_the_stack_are_too_deep() {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                for depth in [60, 1_000, 2_000, 3_000, 5_000, 100_000] {
                    let operators = format!("select 1{}", " + 1".repeat(depth));
                    assert_eq!(
                        parse(&operators).unwrap_err(),
                        crate::Error::TooDeep,
                        "{depth}"
                    );
                    // Postgres' grammar rejects these at a depth of its stack of 10,000 symbols.
                    if depth <= 2_000 {
                        let queries =
                            format!("select {}1{}", "(select ".repeat(depth), ")".repeat(depth));
                        assert_eq!(
                            parse(&queries).unwrap_err(),
                            crate::Error::TooDeep,
                            "{depth}"
                        );
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}

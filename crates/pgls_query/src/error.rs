use thiserror::Error;

/// Error structure representing the basic error scenarios for `pg_query`.
#[derive(Debug, Error, Eq, PartialEq)]
pub enum Error {
    #[error("Invalid statement format: {0}")]
    Conversion(#[from] std::ffi::NulError),
    #[error("Error decoding result: {0}")]
    Decode(prost::DecodeError),
    #[error("Invalid statement: {0}")]
    Parse(String),
    /// libpg_query's PL/pgSQL parser rejected a function body, see [`crate::parse_plpgsql`].
    /// `lineno` is the line of the body that the context of the error names, `compilation of
    /// PL/pgSQL function "f" near line 3`: the line of the statement that PL/pgSQL located last,
    /// so the error is on it or after it.
    #[error("Invalid statement: {message}")]
    Plpgsql {
        message: String,
        lineno: Option<i32>,
    },
    #[error("Error parsing JSON: {0}")]
    InvalidJson(String),
    #[error("Invalid pointer")]
    InvalidPointer,
    #[error("Error scanning: {0}")]
    Scan(String),
    #[error("Error splitting: {0}")]
    Split(String),
    /// Postgres' parser accepts the statement, but its parse tree is nested deeper than prost
    /// decodes: it stops at a depth of 100 messages, e.g. at about 50 terms of
    /// `select 1 + 1 + ...`. Not a syntax error, see [`Self::is_too_deep`].
    #[error("The statement is valid as far as we know, but nested too deeply for us to read")]
    TooDeep,
}

impl From<prost::DecodeError> for Error {
    /// prost reports a tree deeper than its recursion limit of 100 messages like a malformed
    /// message, "failed to decode Protobuf message: ...: recursion limit reached". prost has no
    /// other way to tell, so this looks at the message.
    fn from(err: prost::DecodeError) -> Self {
        if err.to_string().ends_with("recursion limit reached") {
            Error::TooDeep
        } else {
            Error::Decode(err)
        }
    }
}

/// What libpg_query reports when its stack doesn't suffice for the depth of a statement
/// ([`check_stack_depth`]), e.g. when it writes the parse tree of thousands of operators.
///
/// [`check_stack_depth`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/misc/stack_depth.c#L95
const STACK_DEPTH_ERROR: &str = "stack depth limit exceeded";

impl Error {
    /// The error of a statement that libpg_query fails to parse with `message`.
    pub(crate) fn from_parser(message: String) -> Self {
        if message == STACK_DEPTH_ERROR {
            Error::TooDeep
        } else {
            Error::Parse(message)
        }
    }

    /// Whether the statement parses, but its tree is too deep for us to read: nothing is wrong
    /// with the statement, so this is no syntax error.
    pub fn is_too_deep(&self) -> bool {
        matches!(self, Error::TooDeep)
    }
}

/// Convenient Result alias for returning `pg_query::Error`.
pub type Result<T> = core::result::Result<T, Error>;

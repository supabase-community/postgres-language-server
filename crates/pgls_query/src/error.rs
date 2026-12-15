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
    /// The parse tree is nested deeper than prost decodes: it stops at a depth of 100 messages,
    /// e.g. at about 50 terms of `select 1 + 1 + ...`.
    #[error("The statement is nested too deeply to parse")]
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

/// Convenient Result alias for returning `pg_query::Error`.
pub type Result<T> = core::result::Result<T, Error>;

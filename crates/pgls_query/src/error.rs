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

/// What libpg_query reports when it can't write the parse tree of a statement because of its
/// depth, e.g. of thousands of operators: its stack doesn't suffice ([`check_stack_depth`]), or
/// the tree is deeper than the protobuf encoder allows, which also has a check of its stack
/// ([`finish_protobuf`]). How deep a statement can be depends on the stack of the thread.
///
/// [`check_stack_depth`]: https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/misc/stack_depth.c#L95
/// [`finish_protobuf`]: https://github.com/pganalyze/libpg_query/blob/c55d8c6b46520f360c8af3d134585428fb0a5434/src/pg_query_outfuncs_protobuf.c#L356-L379
const TOO_DEEP_ERRORS: [&str; 2] = [
    "stack depth limit exceeded",
    "parse tree is nested too deeply to serialize to protobuf",
];

impl Error {
    /// [`Self::TooDeep`] if that is what `message` of libpg_query says, see [`TOO_DEEP_ERRORS`].
    pub(crate) fn too_deep(message: &str) -> Option<Self> {
        TOO_DEEP_ERRORS.contains(&message).then_some(Error::TooDeep)
    }

    /// Whether the statement parses, but its tree is too deep for us to read: nothing is wrong
    /// with the statement, so this is no syntax error.
    pub fn is_too_deep(&self) -> bool {
        matches!(self, Error::TooDeep)
    }
}

/// Convenient Result alias for returning `pg_query::Error`.
pub type Result<T> = core::result::Result<T, Error>;

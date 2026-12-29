pub(crate) mod filtering;
pub(crate) mod keyword_parser;
pub(crate) mod scoring;

use crate::providers::SqlKeyword;

#[derive(Debug, Clone)]
pub(crate) enum CompletionRelevanceData<'a> {
    Table(&'a pgls_catalog::Table),
    Function(&'a pgls_catalog::Function),
    Column(&'a pgls_catalog::Column),
    Parameter {
        function: &'a pgls_resolve::FunctionContext,
        param: &'a pgls_resolve::FunctionParam,
    },
    /// A parameter of the called function, on the name of a named argument.
    NamedArgument(&'a pgls_catalog::FunctionArg),
    /// The name of a variable or an `ALIAS FOR` of a PL/pgSQL function in scope at the cursor.
    Variable(&'a str),
    Schema(&'a pgls_catalog::Schema),
    Policy(&'a pgls_catalog::Policy),
    Role(&'a pgls_catalog::Role),
    Keyword(&'static SqlKeyword),
    /// A keyword that starts a statement of a PL/pgSQL body, at the start of one.
    PlpgsqlKeyword(&'static str),
    /// A type, as the type of a declaration of a PL/pgSQL body.
    Type(&'a pgls_catalog::PostgresType),
}

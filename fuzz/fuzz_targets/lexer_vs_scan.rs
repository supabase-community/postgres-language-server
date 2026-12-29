//! `pgls_lexer` cuts any text Postgres' scanner (`pgls_query::scan`) accepts into the same tokens,
//! as `Lexed::scanner_difference` compares them. The texts it doesn't compare are counted
//! (`Skips`).

#![no_main]

use libfuzzer_sys::fuzz_target;
use pgls_fuzz::{Skip, Skips};
use pgls_lexer::Uncompared;

static META_COMMAND: Skip = Skip::new("a psql meta-command");
static COPY_DATA: Skip = Skip::new("COPY data");
static PSQL_VARIABLE: Skip = Skip::new("a psql variable");
static AT_PARAM_AFTER_OPERATOR: Skip = Skip::new("an `@name` right after an operator");
static REJECTED: Skip = Skip::new("the scanner rejects the text");
static SKIPS: Skips = Skips::new(
    "lexer_vs_scan",
    &[
        &META_COMMAND,
        &COPY_DATA,
        &PSQL_VARIABLE,
        &AT_PARAM_AFTER_OPERATOR,
        &REJECTED,
    ],
);

fuzz_target!(init: SKIPS.print_at_exit(), |data: &[u8]| {
    let Ok(sql) = std::str::from_utf8(data) else {
        return;
    };
    match pgls_lexer::Lexer::file(sql).lex().scanner_difference() {
        Ok(None) => {}
        Ok(Some(offset)) => panic!(
            "lexer_vs_scan: the lexer's tokens differ from the scanner's at {offset:?}\ninput: {sql:?}"
        ),
        Err(Uncompared::MetaCommand) => META_COMMAND.count(),
        Err(Uncompared::CopyData) => COPY_DATA.count(),
        Err(Uncompared::PsqlVariable) => PSQL_VARIABLE.count(),
        Err(Uncompared::AtParamAfterOperator) => AT_PARAM_AFTER_OPERATOR.count(),
        Err(Uncompared::Rejected) => REJECTED.count(),
    }
});

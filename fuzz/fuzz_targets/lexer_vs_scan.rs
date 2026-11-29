//! `pgls_lexer` cuts any text Postgres' scanner (`pgls_query::scan`) accepts into the same tokens,
//! as `Lexed::scanner_difference` compares them. The texts it doesn't compare are counted
//! (`Skips`).

#![no_main]

use libfuzzer_sys::fuzz_target;
use pgls_fuzz::{Skip, Skips};
use pgls_lexer::Uncompared;

static NUL: Skip = Skip::new("a NUL, where the scanner's C string ends");
static META_COMMAND: Skip = Skip::new("a psql meta-command");
static COPY_DATA: Skip = Skip::new("COPY data");
static PSQL_VARIABLE: Skip = Skip::new("a psql variable");
static AT_PARAM_AFTER_OPERATOR: Skip = Skip::new("an `@name` right after an operator");
static SKIPS: Skips = Skips::new(
    "lexer_vs_scan",
    &[
        &NUL,
        &META_COMMAND,
        &COPY_DATA,
        &PSQL_VARIABLE,
        &AT_PARAM_AFTER_OPERATOR,
    ],
);

fuzz_target!(init: SKIPS.print_at_exit(), |data: &[u8]| {
    let Ok(sql) = std::str::from_utf8(data) else {
        return;
    };
    let lexed = pgls_lexer::lex(sql);
    if let Some(uncompared) = lexed.uncompared() {
        match uncompared {
            Uncompared::Nul => NUL.count(),
            Uncompared::MetaCommand => META_COMMAND.count(),
            Uncompared::CopyData => COPY_DATA.count(),
            Uncompared::PsqlVariable => PSQL_VARIABLE.count(),
            Uncompared::AtParamAfterOperator => AT_PARAM_AFTER_OPERATOR.count(),
        }
        return;
    }
    if let Some(offset) = lexed.scanner_difference() {
        panic!(
            "lexer_vs_scan: the lexer's tokens differ from the scanner's at {offset:?}\ninput: {sql:?}"
        );
    }
});

//! When the whole input parses, the splitter's statements parse one by one to the same statements
//! as the whole (`SplitResult::parser_difference`): the splitter neither cuts a statement in pieces
//! nor merges two. On any text, its ranges are ordered, not empty, in bounds and on char
//! boundaries, and each statement lexed on its own has the input's tokens in its range
//! (`SplitResult::lexer_difference`).
//!
//! One kind of cut is by design: where a `;` is missing, the splitter starts a statement at a
//! statement keyword, even where Postgres reads it as a bare column label (`select 1 select;`,
//! `select x abort`). Inputs with such a cut are skipped (`SplitResult::has_bare_label_cut`),
//! and counted (`Skips`).
//!
//! When the input doesn't parse, the splitter cuts it where Postgres' grammar forces a cut: at a
//! statement keyword where every reading of the input as complete statements cuts
//! (`SplitResult::missed_cut`). The inputs either oracle doesn't compare are counted by reason
//! (`Uncompared`), as are the inputs that aren't SQL and those that parse.
//!
//! Half of the mutations edit the input at token boundaries (`TokenMutator`), keeping an edit
//! whose text Postgres accepts under some reading as complete statements
//! (`SplitResult::has_complete_reading`), which one of the oracles checks; the crossover joins
//! statements of two inputs. libFuzzer's byte edits mostly make text that neither checks.

#![no_main]

use libfuzzer_sys::{fuzz_crossover, fuzz_mutator, fuzz_target, fuzzer_mutate};
use pgls_fuzz::{Skip, Skips, TokenMutator};
use pgls_statement_splitter::{SplitResult, Uncompared};
use pgls_text_size::TextSize;

/// Longer inputs mostly cost time; the splitter's decisions are local.
const INPUT_LEN_MAX: usize = 3000;

static INVALID: Skip = Skip::new("not UTF-8, a NUL or longer than INPUT_LEN_MAX");
static PARSES: Skip = Skip::new("not skipped: the text parses, compared by parser_difference");
static BARE_LABEL_CUT: Skip = Skip::new("a cut without `;` before a keyword (by design)");
static REJECTED: Skip = Skip::new("the parser rejects the text (only the grammar's cuts checked)");
static COPY_DATA: Skip = Skip::new("COPY data in a text the parser rejects");
static NO_COMPLETE_READING: Skip =
    Skip::new("the grammar reads no complete statements in a text the parser rejects");
static TOO_MANY_READINGS: Skip =
    Skip::new("too many readings at once of a text the parser rejects");
static SKIPS: Skips = Skips::new(
    "splitter_vs_parser",
    &[
        &INVALID,
        &PARSES,
        &BARE_LABEL_CUT,
        &REJECTED,
        &COPY_DATA,
        &NO_COMPLETE_READING,
        &TOO_MANY_READINGS,
    ],
);

fuzz_target!(init: SKIPS.print_at_exit(), |data: &[u8]| {
    let Ok(sql) = std::str::from_utf8(data) else {
        INVALID.count();
        return;
    };
    if sql.len() > INPUT_LEN_MAX || sql.contains('\0') {
        INVALID.count();
        return;
    }
    // libpg_query's own splitter mustn't panic on any text either.
    let _ = pgls_query::split_with_parser(sql);
    let split = Split {
        sql,
        result: pgls_statement_splitter::split(sql),
    };
    // On any text, the statements are ordered, not empty, and in bounds and on char boundaries.
    let mut end = TextSize::from(0);
    for &range in &split.result.ranges {
        assert!(
            !range.is_empty()
                && range.start() >= end
                && sql.get(std::ops::Range::<usize>::from(range)).is_some(),
            "splitter_vs_parser: statement empty, overlapping, out of bounds or off a char \
             boundary\nrange {range:?} of {:?}\ninput: {sql:?}",
            split.result.ranges
        );
        end = range.end();
    }
    // On any text, each statement lexed on its own has the input's tokens in its range.
    if let Some(offset) = split.result.lexer_difference(sql) {
        panic!(
            "splitter_vs_parser: a statement lexed on its own differs from the input's tokens at \
             {offset:?}\nstatements: {:?}\ninput: {sql:?}",
            split.texts()
        );
    }
    match split.result.parser_difference(sql, pgls_pretty_print::normalize_ast) {
        Ok(None) => PARSES.count(),
        Ok(Some(_)) if split.result.has_bare_label_cut(sql) => BARE_LABEL_CUT.count(),
        Ok(Some(offset)) => panic!(
            "splitter_vs_parser: the statements differ from the input's at {offset:?}\n\
             statements: {:?}\ninput: {sql:?}",
            split.texts()
        ),
        Err(Uncompared::Rejected) => match split.result.missed_cut(sql) {
            Ok(None) => REJECTED.count(),
            Ok(Some(offset)) => panic!(
                "splitter_vs_parser: the grammar forces a cut at {offset:?} that the splitter \
                 misses\nstatements: {:?}\ninput: {sql:?}",
                split.texts()
            ),
            Err(Uncompared::CopyData) => COPY_DATA.count(),
            Err(Uncompared::NoCompleteReading) => NO_COMPLETE_READING.count(),
            Err(Uncompared::TooManyReadings) => TOO_MANY_READINGS.count(),
            Err(uncompared @ (Uncompared::Rejected | Uncompared::CopyDataOffText)) => {
                unreachable!("missed_cut doesn't compare for {uncompared:?}")
            }
        },
        Err(uncompared @ (Uncompared::CopyData | Uncompared::CopyDataOffText)) => panic!(
            "splitter_vs_parser: the splitter's COPY data is off the input ({uncompared:?})\n\
             statements: {:?}\ninput: {sql:?}",
            split.texts()
        ),
        Err(uncompared @ (Uncompared::NoCompleteReading | Uncompared::TooManyReadings)) => {
            unreachable!("parser_difference doesn't compare for {uncompared:?}")
        }
    }
});

fuzz_mutator!(|data: &mut [u8], size: usize, max_size: usize, seed: u32| {
    TokenMutator::new(seed)
        .mutate(data, size, max_size, SplitResult::has_complete_reading)
        .unwrap_or_else(|| fuzzer_mutate(data, size, max_size))
});

fuzz_crossover!(|data1: &[u8], data2: &[u8], out: &mut [u8], seed: u32| {
    TokenMutator::new(seed).crossover(data1, data2, out)
});

struct Split<'a> {
    sql: &'a str,
    result: SplitResult,
}

impl Split<'_> {
    fn texts(&self) -> Vec<&str> {
        self.result
            .ranges
            .iter()
            .map(|&range| &self.sql[range])
            .collect()
    }
}

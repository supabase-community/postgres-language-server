//! The parses of `split` on text the parser rejects, counted rather than timed.

use std::fs;
use std::path::PathBuf;

use pgls_statement_splitter::ParseCost;

const SLOW_DIR_PATH: &str = "tests/slow/";

/// The most bytes `split` parses per byte of each slow input; the worst of them parses 39.
const PARSED_BYTES_PER_BYTE_MAX: usize = 48;

/// The most bytes `split` normalizes per byte of each slow input: a range it recovers once, and
/// the statements the first pass parses. The worst of them normalizes 4, and 39 when each parse
/// normalized its text.
const NORMALIZED_BYTES_PER_BYTE_MAX: usize = 5;

/// The slow inputs that are one range of keywords held back as operands, from start to end.
const ONE_RANGE_INPUTS: [&str; 2] = [
    "3d66aea668083b4a83182a4aaf29a6a0c6af3f62",
    "b081e2082f61712779f827d26e7d531c4bf6f44c",
];

/// The length the [`ONE_RANGE_INPUTS`] are repeated to at least, in bytes.
const LONG_RANGE_LEN: usize = 64 * 1024;

/// The most bytes `split` parses per byte of a long range: the parses of its recovery at keywords
/// after an operand are limited per range, whatever its length. Both inputs parse 2 or 3, and 19
/// without the limits.
const LONG_RANGE_PARSED_BYTES_PER_BYTE_MAX: usize = 4;

/// The most bytes `split` normalizes per byte of a long range: the range once. Both inputs
/// normalize 1.1, and 2.4 and 2.7 when each parse normalized its text.
const LONG_RANGE_NORMALIZED_BYTES_PER_BYTE_MAX: usize = 2;

#[test]
fn slow_inputs_parse_few_bytes_per_byte() {
    let mut paths: Vec<_> = fs::read_dir(SLOW_DIR_PATH)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_none())
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 12);

    for path in paths {
        let sql = fs::read_to_string(&path).unwrap();
        let (_, cost) = ParseCost::of_split(&sql);
        println!(
            "{}: {} bytes, {} parses, {} parsed bytes, {} per byte, {} normalized bytes",
            path.display(),
            sql.len(),
            cost.parses,
            cost.bytes,
            cost.bytes / sql.len(),
            cost.normalized_bytes,
        );
        assert!(
            cost.bytes <= PARSED_BYTES_PER_BYTE_MAX * sql.len(),
            "{}: {} parsed bytes for {} bytes, {cost:?}",
            path.display(),
            cost.bytes,
            sql.len()
        );
        assert!(
            cost.normalized_bytes <= NORMALIZED_BYTES_PER_BYTE_MAX * sql.len(),
            "{}: {} normalized bytes for {} bytes, {cost:?}",
            path.display(),
            cost.normalized_bytes,
            sql.len()
        );
    }
}

#[test]
fn long_ranges_parse_few_bytes_per_byte() {
    for name in ONE_RANGE_INPUTS {
        let path = PathBuf::from(SLOW_DIR_PATH).join(name);
        let input = fs::read_to_string(&path).unwrap();
        let sql = input.repeat(LONG_RANGE_LEN.div_ceil(input.len()));
        let (_, cost) = ParseCost::of_split(&sql);
        println!(
            "{} repeated: {} bytes, {} parses, {} parsed bytes, {} per byte, {} normalized bytes",
            path.display(),
            sql.len(),
            cost.parses,
            cost.bytes,
            cost.bytes / sql.len(),
            cost.normalized_bytes,
        );
        assert!(
            cost.bytes <= LONG_RANGE_PARSED_BYTES_PER_BYTE_MAX * sql.len(),
            "{} repeated: {} parsed bytes for {} bytes, {cost:?}",
            path.display(),
            cost.bytes,
            sql.len()
        );
        assert!(
            cost.normalized_bytes <= LONG_RANGE_NORMALIZED_BYTES_PER_BYTE_MAX * sql.len(),
            "{} repeated: {} normalized bytes for {} bytes, {cost:?}",
            path.display(),
            cost.normalized_bytes,
            sql.len()
        );
    }
}

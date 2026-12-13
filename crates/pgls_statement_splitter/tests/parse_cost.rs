//! The parses of `split` on text the parser rejects, counted rather than timed.

use std::fs;

use pgls_statement_splitter::ParseCost;

const SLOW_DIR_PATH: &str = "tests/slow/";

/// The most bytes `split` parses per byte of each slow input; the worst of them parses 39.
const PARSED_BYTES_PER_BYTE_MAX: usize = 64;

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
            "{}: {} bytes, {} parses, {} parsed bytes, {} per byte",
            path.display(),
            sql.len(),
            cost.parses,
            cost.bytes,
            cost.bytes / sql.len()
        );
        assert!(
            cost.bytes <= PARSED_BYTES_PER_BYTE_MAX * sql.len(),
            "{}: {} parsed bytes for {} bytes, {cost:?}",
            path.display(),
            cost.bytes,
            sql.len()
        );
    }
}

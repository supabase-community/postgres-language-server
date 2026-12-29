//! Parsing the same statement again must not keep memory. The external scanner is written in C, so
//! only the allocator of the C library sees a leak. The test has its own file, and so its own
//! process: other tests would allocate at the same time.

#![cfg(all(target_os = "linux", target_env = "gnu"))]

/// `struct mallinfo2` of glibc.
/// <https://man7.org/linux/man-pages/man3/mallinfo.3.html>
#[repr(C)]
struct Mallinfo2 {
    arena: usize,
    ordblks: usize,
    smblks: usize,
    hblks: usize,
    hblkhd: usize,
    usmblks: usize,
    fsmblks: usize,
    uordblks: usize,
    fordblks: usize,
    keepcost: usize,
}

unsafe extern "C" {
    fn mallinfo2() -> Mallinfo2;
}

fn bytes_in_use() -> usize {
    // SAFETY: takes no arguments and returns a plain struct, declared as in glibc.
    let info = unsafe { mallinfo2() };
    info.uordblks + info.hblkhd
}

#[test]
fn parsing_a_dollar_quoted_body_again_keeps_no_memory() {
    /// The leak of a start tag per failed scan was about 600 kB for the statement below.
    const GROWTH_BYTES_MAX: usize = 32 * 1024;

    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&pgls_treesitter_grammar::LANGUAGE.into())
        .expect("the grammar loads");
    let sql = "create function f() returns int language sql as $$ select 1 + 2 + 3 + 4 + 5 + 6 + 7 + 8 + 9 + 10 $$;";
    let mut parse = || {
        for _ in 0..1000 {
            let tree = parser.parse(sql, None).expect("Unable to parse!");
            assert!(!tree.root_node().has_error());
        }
    };

    // The parser keeps the memory of its first runs.
    parse();
    let before = bytes_in_use();
    parse();
    let growth = bytes_in_use().saturating_sub(before);
    assert!(growth <= GROWTH_BYTES_MAX, "{growth} bytes");
}

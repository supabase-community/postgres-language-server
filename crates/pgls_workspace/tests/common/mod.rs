//! A global allocator that counts the allocations and bytes of the test binary, for the memory
//! and scale tests.
//! Each test binary that uses it runs a single test, so that nothing else allocates at the same
//! time.
//!
//! Tree-sitter allocates its parsers and trees in C. [`count_native_allocations`] makes it
//! allocate through the counting allocator, so that the cached trees are counted too. Postgres'
//! parser also allocates in C, but only while it parses: the parse results that are cached are
//! Rust values.

#![allow(dead_code, reason = "each test binary uses a different part of it")]

use std::alloc::{GlobalAlloc, Layout, System, handle_alloc_error};
use std::ffi::c_void;
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

pub(crate) static CURRENT: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PEAK: AtomicUsize = AtomicUsize::new(0);
/// Every allocation and growing reallocation, and the bytes they asked for.
pub(crate) static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ALLOCATED: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
            let current = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(current, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            if new_size >= layout.size() {
                let grown = new_size - layout.size();
                ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
                ALLOCATED.fetch_add(grown, Ordering::Relaxed);
                let current = CURRENT.fetch_add(grown, Ordering::Relaxed) + grown;
                PEAK.fetch_max(current, Ordering::Relaxed);
            } else {
                CURRENT.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

pub(crate) const MIB: usize = 1024 * 1024;

pub(crate) fn mib(bytes: usize) -> f64 {
    bytes as f64 / MIB as f64
}

/// Resets the peak to the current usage and returns it.
pub(crate) fn reset_peak() -> usize {
    let current = CURRENT.load(Ordering::Relaxed);
    PEAK.store(current, Ordering::Relaxed);
    current
}

/// The bytes allocated right now.
pub(crate) fn current() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

/// The most bytes allocated at once since the last [`reset_peak`].
pub(crate) fn peak() -> usize {
    PEAK.load(Ordering::Relaxed)
}

/// The number of allocations and the bytes allocated so far.
pub(crate) fn allocated() -> (usize, usize) {
    (
        ALLOCATIONS.load(Ordering::Relaxed),
        ALLOCATED.load(Ordering::Relaxed),
    )
}

/// A migration-style file: per group a table, an index, a SQL function and a query.
pub(crate) fn migration_file(document: usize, groups: usize) -> String {
    let mut sql = String::new();
    for i in 0..groups {
        // Names of one width, so that statements at the end of a larger file don't format
        // differently.
        let i = format!("{i:04}");
        sql.push_str(&format!(
            "create table t{document}_{i} (id bigint primary key, name text not null, status text, created_at timestamp default now());\n\
             create index t{document}_{i}_name_idx on t{document}_{i} (name);\n\
             create function f{document}_{i}(a int, b text) returns int language sql stable as $$ select count(*)::int from t{document}_{i} where id = a and name = b $$;\n\
             select t.id, t.name, f{document}_{i}(1, 'x') from t{document}_{i} t where t.status = 'active' order by t.created_at;\n"
        ));
    }
    sql
}

/// Makes tree-sitter allocate through the counting allocator. Call it before anything uses
/// tree-sitter: memory that it allocated before can't be freed with the new functions.
pub(crate) fn count_native_allocations() {
    static SET: Once = Once::new();
    // SAFETY: called before any tree-sitter allocation of the test, and the functions are a
    // complete malloc/calloc/realloc/free family.
    SET.call_once(|| unsafe {
        tree_sitter::set_allocator(Some(tree_sitter::Allocator {
            malloc: native_malloc,
            calloc: native_calloc,
            realloc: native_realloc,
            free: native_free,
        }));
    });
}

/// C's `free` gets no size, so each allocation starts with a header that holds its size, and
/// is aligned like `malloc`'s.
const HEADER: usize = 16;

/// The layout of an allocation of `size` bytes and its header. tree-sitter's allocator must not
/// return null for a nonzero size (`set_allocator`'s contract), so a size that no layout can hold
/// aborts instead.
fn native_layout(size: usize) -> Layout {
    match size
        .checked_add(HEADER)
        .and_then(|total| Layout::from_size_align(total, HEADER).ok())
    {
        Some(layout) => layout,
        None => std::process::abort(),
    }
}

/// `base`, the allocation of `layout`, with the size written into its header: the memory after
/// the header. A failed allocation goes to [`handle_alloc_error`], since tree-sitter's allocator
/// must not return null.
unsafe fn with_header(base: *mut u8, layout: Layout, size: usize) -> *mut c_void {
    if base.is_null() {
        handle_alloc_error(layout);
    }
    unsafe {
        base.cast::<usize>().write(size);
        base.add(HEADER).cast()
    }
}

/// The start of the allocation of `ptr`, and its size.
unsafe fn header(ptr: *mut c_void) -> (*mut u8, usize) {
    unsafe {
        let base = ptr.cast::<u8>().sub(HEADER);
        (base, base.cast::<usize>().read())
    }
}

unsafe extern "C" fn native_malloc(size: usize) -> *mut c_void {
    let layout = native_layout(size);
    unsafe { with_header(std::alloc::alloc(layout), layout, size) }
}

unsafe extern "C" fn native_calloc(count: usize, size: usize) -> *mut c_void {
    let Some(size) = count.checked_mul(size) else {
        std::process::abort();
    };
    let layout = native_layout(size);
    unsafe { with_header(std::alloc::alloc_zeroed(layout), layout, size) }
}

unsafe extern "C" fn native_realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    if ptr.is_null() {
        return unsafe { native_malloc(size) };
    }
    let new_layout = native_layout(size);
    let (base, old_size) = unsafe { header(ptr) };
    let old_layout = native_layout(old_size);
    unsafe {
        with_header(
            std::alloc::realloc(base, old_layout, new_layout.size()),
            new_layout,
            size,
        )
    }
}

unsafe extern "C" fn native_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let (base, size) = header(ptr);
        std::alloc::dealloc(base, native_layout(size));
    }
}

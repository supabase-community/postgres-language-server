//! C ABI wrappers for Emscripten/WASM.
//!
//! This module provides two independent APIs:
//!
//! 1. **Workspace API** (`pgls_*` functions) - Direct access to parse, lint, format, complete, hover,
//!    definition, references
//! 2. **Language Server API** (`pgls_lsp_*` functions) - LSP JSON-RPC message handling
//!
//! Each API has its own independent workspace. Choose one based on your use case:
//! - Use Workspace API for simple integrations (editors, linters)
//! - Use Language Server API for full LSP protocol support (monaco-languageclient)
//!
//! # Memory Management
//!
//! Strings returned by these functions are allocated on the Rust heap and must be
//! freed by calling `pgls_free_string`. The caller is responsible for freeing
//! all returned strings.
//!
//! # Thread Safety
//!
//! WASM is single-threaded, but we use Mutex for safe global state.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::{Mutex, PoisonError};

use crate::{Range, WasmError, Workspace};

// =============================================================================
// Workspace API - Direct access to parse, lint, complete, hover
// =============================================================================

/// Global workspace instance for the direct API.
static WORKSPACE: Mutex<Option<Workspace>> = Mutex::new(None);

/// Helper to execute code with the workspace.
fn with_workspace<F, T>(f: F) -> T
where
    F: FnOnce(&mut Workspace) -> T,
{
    // A panic in an earlier call poisons the lock. Keep using the workspace instead of failing
    // every later call until the page reloads: WASM is single-threaded, so no call saw it half
    // changed.
    let mut guard = WORKSPACE.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(Workspace::new))
}

/// Convert a C string to a Rust string slice.
/// Returns None if the pointer is null or the string is not valid UTF-8.
///
/// # Safety
/// The pointer must be valid and point to a null-terminated string.
unsafe fn c_str_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees ptr is valid and null-terminated
    unsafe { CStr::from_ptr(ptr).to_str().ok() }
}

/// Convert a Rust string to a C string.
/// Returns a pointer to a null-terminated string allocated on the heap.
/// The caller must free this with `pgls_free_string`.
fn str_to_c_string(s: &str) -> *mut c_char {
    match CString::new(s) {
        Ok(cstr) => cstr.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Convert a Result<String, WasmError> to a C string.
/// On error, returns the error message.
fn result_to_c_string(result: Result<String, WasmError>) -> *mut c_char {
    match result {
        Ok(s) => str_to_c_string(&s),
        Err(e) => str_to_c_string(&format!("ERROR: {e}")),
    }
}

// ============================================================================
// Exported C Functions
// ============================================================================

/// Initialize the workspace. Call this before using other functions.
/// Returns 0 on success, non-zero on failure.
#[unsafe(no_mangle)]
pub extern "C" fn pgls_init() -> i32 {
    with_workspace(|_| 0)
}

/// Free a string that was returned by any pgls_* function.
///
/// # Safety
/// The pointer must have been returned by a pgls_* function and not already freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        // SAFETY: Caller guarantees ptr was allocated by this library
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }
}

/// Set the database schema from a JSON string.
/// Returns NULL on success, or an error message on failure.
/// The returned string (if not NULL) must be freed with `pgls_free_string`.
///
/// The schema is shared between the direct API (pgls_lint, etc.) and
/// the LSP handler (pgls_handle_message).
///
/// # Safety
/// The json pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_set_schema(json: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees json is valid
    let json_str = match unsafe { c_str_to_str(json) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid JSON string pointer"),
    };

    with_workspace(|ws| match ws.set_schema(json_str) {
        Ok(()) => std::ptr::null_mut(),
        Err(e) => str_to_c_string(&format!("ERROR: {e}")),
    })
}

/// Clear the current schema.
#[unsafe(no_mangle)]
pub extern "C" fn pgls_clear_schema() {
    with_workspace(|ws| ws.clear_schema());
}

/// Set the configuration from a JSON string in the shape of `postgres-language-server.jsonc`.
/// It replaces the previous configuration; an empty string goes back to the defaults.
/// Returns NULL on success, or an error message on failure.
/// The returned string (if not NULL) must be freed with `pgls_free_string`.
///
/// # Safety
/// The json pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_configure(json: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees json is valid
    let json_str = match unsafe { c_str_to_str(json) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid JSON string pointer"),
    };

    with_workspace(|ws| match ws.configure(json_str) {
        Ok(()) => std::ptr::null_mut(),
        Err(e) => str_to_c_string(&format!("ERROR: {e}")),
    })
}

/// Insert or update a file in the workspace.
/// Returns NULL on success, or an error message on failure.
///
/// # Safety
/// Both path and content pointers must be valid and point to null-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_insert_file(
    path: *const c_char,
    content: *const c_char,
) -> *mut c_char {
    // SAFETY: Caller guarantees path is valid
    let path_str = match unsafe { c_str_to_str(path) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid path pointer"),
    };
    // SAFETY: Caller guarantees content is valid
    let content_str = match unsafe { c_str_to_str(content) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid content pointer"),
    };

    with_workspace(|ws| {
        ws.insert_file(path_str, content_str);
        std::ptr::null_mut()
    })
}

/// Remove a file from the workspace.
///
/// # Safety
/// The path pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_remove_file(path: *const c_char) {
    // SAFETY: Caller guarantees path is valid
    if let Some(path_str) = unsafe { c_str_to_str(path) } {
        with_workspace(|ws| ws.remove_file(path_str));
    }
}

/// Lint a file and return diagnostics as JSON.
/// Returns a JSON array of diagnostics, or an error message starting with "ERROR:".
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The path pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_lint(path: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees path is valid
    let path_str = match unsafe { c_str_to_str(path) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid path pointer"),
    };

    with_workspace(|ws| {
        let result = ws.lint(path_str).map(|diagnostics| {
            serde_json::to_string(&diagnostics).unwrap_or_else(|e| format!("ERROR: {e}"))
        });
        result_to_c_string(result)
    })
}

/// Read an optional options JSON string. A null pointer means "use defaults".
///
/// # Safety
/// The pointer must be null or point to a valid null-terminated string.
unsafe fn options_from_ptr<'a>(options: *const c_char) -> Result<&'a str, WasmError> {
    if options.is_null() {
        return Ok("");
    }
    // SAFETY: Caller guarantees options is valid
    unsafe { c_str_to_str(options) }
        .ok_or_else(|| WasmError::InvalidOptions("Invalid options pointer".to_string()))
}

/// Format a file in the workspace.
/// `options` is a JSON object mirroring the `format` section of the configuration file,
/// or NULL / an empty string for defaults.
/// Returns a JSON `FormatResult` (`{"formatted": ..., "diagnostics": [...]}`),
/// or an error message starting with "ERROR:".
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The path pointer must be valid and point to a null-terminated UTF-8 string.
/// The options pointer must be NULL or point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_format(path: *const c_char, options: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees path is valid
    let path_str = match unsafe { c_str_to_str(path) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid path pointer"),
    };
    // SAFETY: Caller guarantees options is NULL or valid
    let options_str = match unsafe { options_from_ptr(options) } {
        Ok(s) => s,
        Err(e) => return str_to_c_string(&format!("ERROR: {e}")),
    };

    with_workspace(|ws| {
        let result = ws
            .format(path_str, options_str)
            .map(|result| serde_json::to_string(&result).unwrap_or_else(|e| format!("ERROR: {e}")));
        result_to_c_string(result)
    })
}

/// Format a SQL string without adding it to the workspace.
/// See `pgls_format` for the options and result format.
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The sql pointer must be valid and point to a null-terminated UTF-8 string.
/// The options pointer must be NULL or point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_format_sql(
    sql: *const c_char,
    options: *const c_char,
) -> *mut c_char {
    // SAFETY: Caller guarantees sql is valid
    let sql_str = match unsafe { c_str_to_str(sql) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid SQL pointer"),
    };
    // SAFETY: Caller guarantees options is NULL or valid
    let options_str = match unsafe { options_from_ptr(options) } {
        Ok(s) => s,
        Err(e) => return str_to_c_string(&format!("ERROR: {e}")),
    };

    with_workspace(|ws| {
        let result = ws
            .format_sql(sql_str, options_str)
            .map(|result| serde_json::to_string(&result).unwrap_or_else(|e| format!("ERROR: {e}")));
        result_to_c_string(result)
    })
}

/// Get completions at a position in a file.
/// Returns a JSON array of completion items, or an error message starting with "ERROR:".
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The path pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_complete(path: *const c_char, offset: u32) -> *mut c_char {
    // SAFETY: Caller guarantees path is valid
    let path_str = match unsafe { c_str_to_str(path) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid path pointer"),
    };

    with_workspace(|ws| {
        let result = ws.complete(path_str, offset).map(|completions| {
            serde_json::to_string(&completions).unwrap_or_else(|e| format!("ERROR: {e}"))
        });
        result_to_c_string(result)
    })
}

/// Get hover information at a position in a file.
/// Returns the hover text (markdown), or NULL if no hover info is available,
/// or an error message starting with "ERROR:".
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The path pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_hover(path: *const c_char, offset: u32) -> *mut c_char {
    // SAFETY: Caller guarantees path is valid
    let path_str = match unsafe { c_str_to_str(path) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid path pointer"),
    };

    with_workspace(|ws| match ws.hover(path_str, offset) {
        Ok(Some(text)) => str_to_c_string(&text),
        Ok(None) => std::ptr::null_mut(),
        Err(e) => str_to_c_string(&format!("ERROR: {e}")),
    })
}

/// Get where the name at a position in a file is declared.
/// Returns a JSON array of ranges (byte offsets), or an error message starting with "ERROR:".
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The path pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_definition(path: *const c_char, offset: u32) -> *mut c_char {
    // SAFETY: Caller guarantees path is valid
    let path_str = match unsafe { c_str_to_str(path) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid path pointer"),
    };

    with_workspace(|ws| {
        let result = ws.definition(path_str, offset).map(|ranges| {
            let ranges: Vec<Range> = ranges.into_iter().map(Range::from).collect();
            serde_json::to_string(&ranges).unwrap_or_else(|e| format!("ERROR: {e}"))
        });
        result_to_c_string(result)
    })
}

/// Get the uses of the name at a position in a file, in order, with its declaration first if
/// `include_declaration` is set.
/// Returns a JSON array of ranges (byte offsets), or an error message starting with "ERROR:".
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The path pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_references(
    path: *const c_char,
    offset: u32,
    include_declaration: bool,
) -> *mut c_char {
    // SAFETY: Caller guarantees path is valid
    let path_str = match unsafe { c_str_to_str(path) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid path pointer"),
    };

    with_workspace(|ws| {
        let result = ws
            .references(path_str, offset, include_declaration)
            .map(|ranges| {
                let ranges: Vec<Range> = ranges.into_iter().map(Range::from).collect();
                serde_json::to_string(&ranges).unwrap_or_else(|e| format!("ERROR: {e}"))
            });
        result_to_c_string(result)
    })
}

/// Parse SQL and return any parse errors.
/// Returns a JSON array of error messages, or an empty array if parsing succeeded.
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The sql pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_parse(sql: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees sql is valid
    let sql_str = match unsafe { c_str_to_str(sql) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid SQL pointer"),
    };

    with_workspace(|ws| {
        let errors = ws.parse(sql_str);
        let json = serde_json::to_string(&errors).unwrap_or_else(|e| format!("ERROR: {e}"));
        str_to_c_string(&json)
    })
}

/// Split SQL into individual statements.
/// Returns a JSON array of `Statement` objects, each with `sql`, `start`, and `end`.
/// The returned string must be freed with `pgls_free_string`.
///
/// # Safety
/// The sql pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_split_statements(sql: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees sql is valid
    let sql_str = match unsafe { c_str_to_str(sql) } {
        Some(s) => s,
        None => return str_to_c_string("ERROR: Invalid SQL pointer"),
    };

    with_workspace(|ws| {
        let statements = ws.split_statements(sql_str);
        let json = serde_json::to_string(&statements).unwrap_or_else(|e| format!("ERROR: {e}"));
        str_to_c_string(&json)
    })
}

/// Get the version of the library.
/// The returned string must be freed with `pgls_free_string`.
#[unsafe(no_mangle)]
pub extern "C" fn pgls_version() -> *mut c_char {
    str_to_c_string(pgls_env::VERSION)
}

/// Does one step of the work that the first completion would otherwise do: it compiles a query
/// that completions, hover and other features need. Call it with 0, 1, 2 and so on until it returns
/// 0. The steps are separate so that the caller can handle messages in between; a call takes tens of
/// milliseconds, or nothing if that query was used already.
///
/// The queries are shared by the Workspace API and the Language Server API.
#[unsafe(no_mangle)]
pub extern "C" fn pgls_warm_up(step: u32) -> i32 {
    let compiled = usize::try_from(step).is_ok_and(pgls_treesitter::compile_query);
    i32::from(compiled)
}

// =============================================================================
// Language Server API - LSP JSON-RPC message handling
// =============================================================================

use crate::lsp::LspHandler;

/// Global LSP handler instance with its own independent workspace.
static LSP_HANDLER: Mutex<Option<LspHandler>> = Mutex::new(None);

/// Handle an LSP JSON-RPC message.
///
/// This is part of the Language Server API, which is separate from the Workspace API.
/// The LSP handler manages its own workspace internally and handles document lifecycle
/// through LSP notifications (didOpen, didChange, didClose).
///
/// Use the `pgls/setSchema` notification to set the database schema:
/// ```json
/// {"jsonrpc":"2.0","method":"pgls/setSchema","params":{"schema":"..."}}
/// ```
///
/// The configuration comes as the `initializationOptions` of `initialize` or with
/// `workspace/didChangeConfiguration`.
///
/// Returns a JSON array of outgoing messages (response + notifications).
/// The returned string must be freed with `pgls_free_string`.
///
/// # Usage with Web Workers
///
/// The web worker should iterate over the returned array and send each message
/// separately via `postMessage`, as `BrowserMessageReader` expects individual messages.
///
/// # Safety
/// The message pointer must be valid and point to a null-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pgls_lsp_handle_message(message: *const c_char) -> *mut c_char {
    // SAFETY: Caller guarantees message is valid
    let msg = match unsafe { c_str_to_str(message) } {
        Some(s) => s,
        None => return str_to_c_string("[]"),
    };

    // Like the workspace API, keep using the handler after a panic poisoned the lock.
    let mut guard = LSP_HANDLER.lock().unwrap_or_else(PoisonError::into_inner);
    let response = guard
        .get_or_insert_with(LspHandler::new)
        .handle_message(msg);
    str_to_c_string(&response)
}

#[cfg(test)]
mod tests {
    use pgls_text_size::TextRange;

    use super::*;

    #[test]
    fn test_ffi_init() {
        assert_eq!(pgls_init(), 0);
    }

    #[test]
    fn test_ffi_version() {
        let version = pgls_version();
        assert!(!version.is_null());
        unsafe {
            let version_str = CStr::from_ptr(version).to_str().unwrap();
            assert_eq!(version_str, pgls_env::VERSION);
            pgls_free_string(version);
        }
    }

    #[test]
    fn test_ffi_warm_up_ends() {
        let steps = (0..100).take_while(|step| pgls_warm_up(*step) == 1).count();
        assert!((1..100).contains(&steps), "{steps}");
        assert_eq!(pgls_warm_up(u32::MAX), 0);
    }

    #[test]
    fn test_ffi_insert_and_lint() {
        pgls_init();

        let path = CString::new("/test.sql").unwrap();
        let content = CString::new("SELECT 1;").unwrap();

        unsafe {
            let result = pgls_insert_file(path.as_ptr(), content.as_ptr());
            assert!(result.is_null()); // Success

            let diagnostics = pgls_lint(path.as_ptr());
            assert!(!diagnostics.is_null());
            let diagnostics_str = CStr::from_ptr(diagnostics).to_str().unwrap();
            assert!(diagnostics_str.starts_with('['));
            pgls_free_string(diagnostics);
        }
    }

    // The ranges of a PL/pgSQL variable are checked over the WASM build in the package's tests:
    // a native build that unifies `pgls_workspace/db`, as `cargo nextest run --workspace` does,
    // doesn't read the schema `pgls_set_schema` sets.
    #[test]
    fn test_ffi_definition_and_references() {
        pgls_init();

        let range = Range::from(TextRange::new(68.into(), 69.into()));
        assert_eq!(
            serde_json::to_string(&range).unwrap(),
            r#"{"start":68,"end":69}"#
        );

        let path = CString::new("/ffi-definition.sql").unwrap();
        let content = CString::new("select 1;").unwrap();

        unsafe {
            assert!(pgls_insert_file(path.as_ptr(), content.as_ptr()).is_null());

            let result = pgls_definition(path.as_ptr(), 0);
            assert_eq!(CStr::from_ptr(result).to_str().unwrap(), "[]");
            pgls_free_string(result);

            let result = pgls_references(path.as_ptr(), 0, true);
            assert_eq!(CStr::from_ptr(result).to_str().unwrap(), "[]");
            pgls_free_string(result);

            let missing = CString::new("/missing.sql").unwrap();
            let result = pgls_definition(missing.as_ptr(), 0);
            let result_str = CStr::from_ptr(result).to_str().unwrap();
            assert!(result_str.starts_with("ERROR:"), "{result_str}");
            pgls_free_string(result);
        }
    }

    #[test]
    fn test_ffi_parse() {
        pgls_init();

        unsafe {
            // Valid SQL
            let sql = CString::new("SELECT 1;").unwrap();
            let result = pgls_parse(sql.as_ptr());
            assert!(!result.is_null());
            let result_str = CStr::from_ptr(result).to_str().unwrap();
            assert_eq!(result_str, "[]"); // No errors
            pgls_free_string(result);

            // Invalid SQL
            let sql = CString::new("SELEC 1;").unwrap();
            let result = pgls_parse(sql.as_ptr());
            assert!(!result.is_null());
            let result_str = CStr::from_ptr(result).to_str().unwrap();
            assert!(result_str.contains("error") || result_str.len() > 2); // Has errors
            pgls_free_string(result);
        }
    }

    #[test]
    fn test_ffi_format() {
        pgls_init();

        unsafe {
            let sql = CString::new(r#"CREATE TABLE "public"."t" ("id" "uuid" NOT NULL)"#).unwrap();
            let options = CString::new(r#"{"keywordCase":"upper"}"#).unwrap();
            let result = pgls_format_sql(sql.as_ptr(), options.as_ptr());
            assert!(!result.is_null());
            let result_str = CStr::from_ptr(result).to_str().unwrap();
            let parsed: serde_json::Value = serde_json::from_str(result_str).unwrap();
            assert_eq!(
                parsed["formatted"],
                "CREATE TABLE public.t (id uuid NOT NULL);"
            );
            assert_eq!(parsed["diagnostics"], serde_json::json!([]));
            pgls_free_string(result);

            // NULL options use defaults
            let path = CString::new("/ffi-format.sql").unwrap();
            assert!(pgls_insert_file(path.as_ptr(), sql.as_ptr()).is_null());
            let result = pgls_format(path.as_ptr(), std::ptr::null());
            assert!(!result.is_null());
            let result_str = CStr::from_ptr(result).to_str().unwrap();
            let parsed: serde_json::Value = serde_json::from_str(result_str).unwrap();
            assert_eq!(
                parsed["formatted"],
                "create table public.t (id uuid not null);"
            );
            pgls_free_string(result);

            // Invalid options
            let options = CString::new("{\"keywordCase\":1}").unwrap();
            let result = pgls_format(path.as_ptr(), options.as_ptr());
            let result_str = CStr::from_ptr(result).to_str().unwrap();
            assert!(
                result_str.starts_with("ERROR: Invalid options"),
                "{result_str}"
            );
            pgls_free_string(result);
        }
    }

    #[test]
    fn test_ffi_split_statements() {
        pgls_init();

        unsafe {
            let sql = CString::new("SELECT 1; SELECT 2;").unwrap();
            let result = pgls_split_statements(sql.as_ptr());
            assert!(!result.is_null());
            let result_str = CStr::from_ptr(result).to_str().unwrap();
            let parsed: Vec<serde_json::Value> = serde_json::from_str(result_str).unwrap();
            assert_eq!(parsed.len(), 2);
            assert_eq!(parsed[0]["sql"], "SELECT 1;");
            assert_eq!(parsed[0]["start"], 0);
            assert_eq!(parsed[0]["end"], 9);
            assert_eq!(parsed[1]["sql"], "SELECT 2;");
            pgls_free_string(result);
        }
    }
}

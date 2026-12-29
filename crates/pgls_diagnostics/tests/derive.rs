//! The `Diagnostic` derive on the kinds of structs it supports.

use pgls_diagnostics::{Diagnostic, PrintDescription};

#[derive(Debug, Diagnostic)]
#[diagnostic(category = "flags/invalid", severity = Error)]
struct Tuple(
    #[message]
    #[description]
    String,
);

#[test]
fn a_tuple_struct_can_derive_diagnostic() {
    let diagnostic = Tuple("the message".into());
    assert_eq!(PrintDescription(&diagnostic).to_string(), "the message");
}

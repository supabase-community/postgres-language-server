//! Editor sessions against the language server, read from the input by
//! `pgls_lsp::testing::simulation::Session::generate`, with the checks of the simulation test
//! (`crates/pgls_lsp/tests/simulation.rs`): diagnostics only for versions the client had and
//! never older ones, nothing after a close, every request answers, and in the end cleared
//! diagnostics of the closed documents and those of a fresh server of the open ones. The messages
//! go through the real transport, without waiting for each other. Without a database.
//! libFuzzer's panic hook aborts on any panic, also on one the server catches.

#![no_main]

use arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;
use pgls_lsp::testing::simulation::{Session, Simulation};

fuzz_target!(|data: &[u8]| {
    if let Ok(session) = Session::generate(&mut Unstructured::new(data), false) {
        Simulation::run(None, session);
    }
});

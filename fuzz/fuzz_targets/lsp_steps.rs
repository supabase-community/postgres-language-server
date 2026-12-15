//! The seeded simulation with faults of `pgls_lsp::testing::Walk`, with the choices read from the
//! input instead of a seed: the session's steps (`SessionState::step`) against a real
//! `WorkspaceServer` that talks to simulated databases on a simulated clock, with faults, settings
//! changes, schema changes and time jumps. No transport, no runtime and no real time, so it runs
//! far more inputs a second than `lsp_sessions`, which covers the shell around the same steps.
//! The oracles are the walk's checks after every step (I1, I2, I9, I10, W1, W2, W3) and at the
//! settles (I5, so that no document stays stale while its database is reachable, and W5).
//! libFuzzer's panic hook aborts on any panic.

#![no_main]

use libfuzzer_sys::fuzz_target;
use pgls_lsp::testing::Walk;

fuzz_target!(|data: &[u8]| {
    Walk::run_input(data);
});

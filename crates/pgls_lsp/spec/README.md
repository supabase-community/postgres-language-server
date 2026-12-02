# A TLA+ model of the diagnostics pipeline

`LspDiagnostics.tla` models how the server turns the client's `didOpen`, `didChange`, `didClose` and configuration changes of one document into `publishDiagnostics`, as `session.rs`, `documents.rs` and `handlers/text_document.rs` do it. Change it in the same pull request as the publishing, closing or document logic there. Every action's comment names the function it stands for.

It checks that:

- `DiagnosticsMatchTheirText`: published diagnostics carry the version of the text they were computed from;
- `NoDiagnosticsAfterClose`: nothing of an open is published after its close cleared it;
- `Monotonic`: within one open, the published version never goes back;
- `NoDocumentWithoutItsFile`: the session holds no document whose file the workspace closed, so a request that finds its document current can read the file;
- `EventuallyConverged`: once the client stops, it shows what a fresh server would.

## Variables

| Variable | Stands for |
|---|---|
| `cOpen`, `cEp`, `cVer`, `cCfg` | the client: whether the document is open, how many times it was opened, its version, the configuration changes sent |
| `msgs` | the notifications in flight, in order |
| `shown`, `clearedEp` | what the client shows, and the newest open whose close it received (a ghost) |
| `docs` | `Session::documents[url]`, named `<<open, version>>` for its `Arc`, with `Document::published_run`; written by `insert_document` and `close_document` |
| `ws` | the workspace's copy of the file: `open_file`, `change_file`, `close_file` |
| `cfg` | the settings the workspace analyses with: `set_client_overrides` |
| `nextRun` | `Session::diagnostics_runs`: `next_diagnostics_run` |
| `debounce` | the pending task of `schedule_diagnostics`, aborted by `cancel_pending_diagnostics` |
| `runs` | `update_diagnostics` runs before they take the lock |
| `lockQ` | the waiters of `Session::publishing`, a FIFO tokio mutex, in `publish_run` and `close_document` |
| `hPhase`, `hChange` | `did_change` between `insert_document` and `change_file` |
| `hWait` | what the last handler awaits, when handlers run one at a time |

## Left out

One URL. No timing: a debounce can fire at any time. Not modelled: save, the checks against the database and their recovery, the reload of watched files, and requests and their cancellation. `NoDocumentWithoutItsFile` stands in for "a request never finds a closed document current" (#1487, #1489). Overlapping handlers are unbounded, where the transport runs 4 at a time.

The `await`s of `Activity::pause` do nothing in a release build, so `close_document`'s removal and its wait for the lock are one step. A reopen's run then always queues behind the close and publishes after the clear, and the check for a reopen only saves a needless clear: the model passes without it. It matters when the close suspends between the two, as at `AwaitPoint::Close` under the `testing` feature.

## Configurations

Each flag in the spec turns on one guard the code acquired with a fix. The `Current` configurations turn them all on and must pass; each `Without<PR>` turns one off and must fail with that fix's race.

| Config | Handlers | Expected |
|---|---|---|
| `Current` | one at a time, as the test client runs them | pass |
| `CurrentConcurrent` | overlapping, as the stdio transport runs them | pass |
| `Without760` | one at a time | `NoDiagnosticsAfterClose` |
| `Without1008` | one at a time | `NoDiagnosticsAfterClose` |
| `Without1266Version` | one at a time | `DiagnosticsMatchTheirText` |
| `Without1266Lock` | one at a time | `NoDiagnosticsAfterClose` |
| `Without1420` | one at a time | `EventuallyConverged` |
| `Without1477` | overlapping | `EventuallyConverged` |
| `Without1489` | overlapping | `NoDocumentWithoutItsFile` |

The bounds are two opens, one configuration change, and versions up to 3 (`MaxVersion`), or up to 2 with overlapping handlers: liveness keeps the whole state graph, and `CurrentConcurrent` at version 3 takes over 16 GB. `Current` explores 493k states in 11 s and 340 MB, `CurrentConcurrent` 684k in 15 s and 460 MB; the failing ones take about a second.

## Running it

```bash
cargo install --locked everystate --version 0.4.6
crates/pgls_lsp/spec/check.sh                                        # every configuration
everystate -config CurrentConcurrent.cfg LspDiagnostics.tla          # one, from this directory
```

[everystate](https://github.com/mattzcarey/everystate) is a TLC-compatible model checker, so TLC checks the same files. It exits 0 on a pass, 12 on a broken invariant and 13 on broken liveness, and prints the shortest counterexample. The `LSP Model` workflow runs `check.sh` on pull requests that change the modelled files, and nightly.

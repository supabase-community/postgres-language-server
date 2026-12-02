# A TLA+ model of the diagnostics pipeline

`LspDiagnostics.tla` models how the server turns the client's `didOpen`, `didChange`, `didClose` and configuration changes of one document into `publishDiagnostics`, as `SessionState::step` in `session_state.rs` does it, one action per event. Change it in the same pull request as the logic there. Every action's comment names the event or effect it stands for.

It checks that:

- `DiagnosticsMatchTheirText`: published diagnostics carry the version of the text they were computed from;
- `NoDiagnosticsAfterClose`: nothing of an open is published after its close cleared it;
- `Monotonic`: within one open, the published version never goes back;
- `NoDocumentWithoutItsFile`: the workspace has the document's text exactly while it is open, so a request on a snapshot reads that text;
- `ClearsOncePerClose`: a clear follows only the newest close: the client never receives the clear of an open after a publish of a later one, which it would read as a second clear;
- `EventuallyConverged`: once the client stops, it shows what a fresh server would.

## Variables

| Variable | Stands for |
|---|---|
| `cOpen`, `cEp`, `cVer`, `cCfg` | the client: whether the document is open, how many times it was opened, its version, the configuration changes sent |
| `msgs` | the messages the task hasn't stepped yet, in the order the client sent them (`Session::send`) |
| `shown`, `clearedEp`, `seenEp` | what the client shows, the newest open whose close it received, and the newest open it received a publish of (ghosts) |
| `open`, `doc`, `run`, `wanted`, `pending` | the document's `Slot`; `doc` has the generation, and the ghost `ep` |
| `nextGen`, `nextRun` | `SessionState::next_generation`, `next_run` |
| `runs` | the `Analyse` effects in flight, before and after they read the workspace |
| `flight` | the `Send` effects in flight |
| `writes` | workspace writes a step left for later, only without `WritesInStep` |
| `ws`, `cfg` | the workspace's copy of the file, and its settings |

## Left out

One URL. No timing: a debounce can fire at any time. Not modelled: save, the checks against the database and their recovery, the reload of watched files, and requests and their cancellation. `NoDocumentWithoutItsFile` stands in for "a request never answers for a text the document no longer has" (#1487, #1489). The model assumes what the code assumes: the task sees the messages in the order the client sent them (`session::tests::the_channel_keeps_the_order_of_its_senders`).

## Configurations

Each flag in the spec turns on one rule of the core that stands for a guard the code acquired with a fix. `Current` turns them all on and must pass; each `Without<PR>` turns off the rules that close that fix's race and must fail with it. The core closes some races with one rule, so `Without1008` and `Without1266Version` turn off two.

| Config | Off | Expected |
|---|---|---|
| `Current` | nothing | pass |
| `Without760` | `OpenCheck` | `NoDiagnosticsAfterClose` |
| `Without1008` | `GenerationCheck`, `CurrentRunOnly` | `DiagnosticsMatchTheirText` |
| `Without1266Version` | `ResultVersionCheck`, `WritesInStep` | `DiagnosticsMatchTheirText` |
| `Without1266Lock` | `OnePublish` | `NoDiagnosticsAfterClose` |
| `Without1420` | `CurrentRunOnly` | `EventuallyConverged` |
| `Without1477` | `OnePublish` | `EventuallyConverged` |
| `Without1489` | `WritesInStep` | `NoDocumentWithoutItsFile` |
| `Without1496` | `OnePublish` | `ClearsOncePerClose` |

The bounds are two opens, one configuration change, and versions up to 2 (`MaxVersion`): liveness keeps the whole state graph, and version 3 has 21.5M states. `Current` explores 320k states in about 8 s; the failing ones take about a second.

## Running it

```bash
cargo install --locked everystate --version 0.4.6
crates/pgls_lsp/spec/check.sh                                        # every configuration
everystate -config Current.cfg LspDiagnostics.tla                    # one, from this directory
```

[everystate](https://github.com/mattzcarey/everystate) is a TLC-compatible model checker, so TLC checks the same files. It exits 0 on a pass, 12 on a broken invariant and 13 on broken liveness, and prints the shortest counterexample. The `LSP Model` workflow runs `check.sh` on pull requests that change the modelled files, and nightly.

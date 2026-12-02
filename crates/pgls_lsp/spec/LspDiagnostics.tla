---------------------------- MODULE LspDiagnostics ----------------------------
(***************************************************************************)
(* The document -> diagnostics pipeline of pgls_lsp, for ONE document URL. *)
(* README.md says what is left out, the bounds, and how to check it.      *)
(*                                                                         *)
(* Code (as of #1496):                                                     *)
(*   handlers/text_document.rs  did_open, did_change, did_close            *)
(*   session.rs  update_diagnostics, publish_run, close_document,          *)
(*               schedule_diagnostics, cancel_pending_diagnostics,         *)
(*               set_client_overrides -> update_all_diagnostics            *)
(*   documents.rs  Document::publishes_run                                 *)
(*   tower-lsp-server 0.23 transport.rs: handlers run as futures in one    *)
(*               buffer_unordered(4): a handler's code up to its first     *)
(*               Pending await runs atomically, in arrival order; the rest *)
(*               interleaves with later handlers.                          *)
(*                                                                         *)
(* Identity: every Document Arc is named <<ep, ver>>, ep = the how-manyth  *)
(* time the client opened the document (a ghost the server never sees).    *)
(* Arc::ptr_eq is equality of <<ep, ver>>; the version alone repeats on a  *)
(* reopen.                                                                 *)
(*                                                                         *)
(* The flags switch on the guards the code acquired over time, so each     *)
(* historic bug is one .cfg that turns one of them off:                    *)
(*   CheckBeforePublish  #760  discard if the doc is no longer current     *)
(*   IdentityCheck       #1008 compare Arcs, not version numbers           *)
(*   ResultVersionCheck  #1266 fix 1: workspace result.version == captured *)
(*   LockPublish         #1266 fix 2: check+publish and remove+clear under *)
(*                       Session::publishing (a FIFO tokio mutex)          *)
(*   RunOrder            #1420 Document::publishes_run                     *)
(*   CloseKeepsReopened  #1477 close_document neither removes nor clears   *)
(*                       a document opened again while it waits            *)
(*   CloseForgetsFirst   #1489 close_document removes the document before  *)
(*                       it waits for the lock; FALSE = #1477's order:     *)
(*                       remove under the lock if it is the Arc that was   *)
(*                       open when the close arrived                       *)
(*   ClearsOnce          #1496 close_document clears only as the newest    *)
(*                       close of the URL (Session::closing), and returns  *)
(*                       at once without a document; needs #1489           *)
(*   ConcurrentHandlers  TRUE = the stdio transport (handlers overlap);    *)
(*                       FALSE = the test client in testing/mod.rs, which  *)
(*                       awaits each notification's handler to the end.    *)
(***************************************************************************)
EXTENDS Naturals, Sequences

CONSTANTS
    MaxVersion,        \* highest client version of one open
    OpenVersion,       \* version a didOpen carries (the same on every reopen)
    MaxOpens,          \* how many times the client opens the document
    MaxCfg,            \* how many configuration changes the client sends
    CheckBeforePublish, IdentityCheck, ResultVersionCheck, LockPublish, RunOrder,
    CloseKeepsReopened, CloseForgetsFirst, ClearsOnce, ConcurrentHandlers

ASSUME ClearsOnce => CloseForgetsFirst

VARIABLES
    \* ---- client ----
    cOpen,        \* the client has the document open
    cEp,          \* how many times it opened it (ghost epoch of the open one)
    cVer,         \* its current version
    cCfg,         \* configuration changes it sent
    msgs,         \* notifications sent, not yet picked up by the server (FIFO)
    shown,        \* the last publishDiagnostics the client received
    clearedEp,    \* ghost: the newest open whose close cleared the diagnostics it shows
    seenEp,       \* ghost: the newest open the client received a publish of
    \* ---- server ----
    docs,         \* Session::documents[url]: [ep, ver, pub]; ep = 0: absent. pub = published_run
    ws,           \* the workspace's copy of the file: [ep, ver]; ep = 0: closed
    cfg,          \* the settings version the workspace analyses with
    nextRun,      \* Session::diagnostics_runs + 1
    debounce,     \* a debounced diagnostics task is pending (abortable)
    runs,         \* diagnostics runs before they reach the publishing lock
    closes,       \* closes that removed their document, before they queue for the lock
    closing,      \* Session::closing[url]: <<ep, ver>> the newest close removed; NoTxt: none
    lockQ,        \* lock users, FIFO; with LockPublish the head holds the lock
    hPhase,       \* "idle" or "change": did_change between its two writes
    hChange,      \* <<ep, ver>> of the change in progress
    hWait         \* what the last handler awaits (only matters without ConcurrentHandlers)

client == <<cOpen, cEp, cVer, cCfg, msgs, shown, clearedEp, seenEp>>
server == <<docs, ws, cfg, nextRun, debounce, runs, closes, closing, lockQ, hPhase, hChange,
           hWait>>
vars   == <<client, server>>

NoDoc   == [ep |-> 0, ver |-> 0, pub |-> 0]
NoWs    == [ep |-> 0, ver |-> 0]
NoTxt   == <<0, 0>>
NoWait  == [k |-> "none", id |-> 0]
Cleared(e) == [kind |-> "cleared", ep |-> e, ver |-> 0, txt |-> NoTxt, cfg |-> 0]
Max(a, b) == IF a > b THEN a ELSE b
Remove(s, i) == SubSeq(s, 1, i - 1) \o SubSeq(s, i + 1, Len(s))

\* Session::is_current_document (Arc::ptr_eq), or #760's version comparison.
IsCurrent(d) ==
    /\ docs.ep /= 0
    /\ IF IdentityCheck THEN <<docs.ep, docs.ver>> = d ELSE docs.ver = d[2]

\* The check publish_run makes under the lock: is_current_document && publishes_run(run).
RunPasses(id, d) ==
    /\ CheckBeforePublish => IsCurrent(d)
    /\ RunOrder => docs.pub < id

\* publishes_run is only called when the document is current, and records the run.
DocsAfterCheck(id, d) ==
    IF RunOrder /\ IsCurrent(d) THEN [docs EXCEPT !.pub = Max(docs.pub, id)] ELSE docs

\* update_diagnostics up to its first await: self.document(url), next_diagnostics_run().
\* No document: Err(NotFound), no run.
StartRun ==
    IF docs.ep = 0
    THEN /\ UNCHANGED <<runs, nextRun>>
    ELSE /\ runs' = runs \cup {[id |-> nextRun, d |-> <<docs.ep, docs.ver>>, st |-> "compute",
                               rv |-> 0, rt |-> NoTxt, rc |-> 0]}
         /\ nextRun' = nextRun + 1

RunWait == IF docs.ep = 0 THEN NoWait ELSE [k |-> "run", id |-> nextRun]

HandlerDone ==
    \/ hWait.k = "none"
    \/ /\ hWait.k = "run"
       /\ \A r \in runs : r.id /= hWait.id
       /\ \A i \in 1..Len(lockQ) : ~(lockQ[i].k = "run" /\ lockQ[i].id = hWait.id)
    \/ /\ hWait.k = "close"
       /\ \A c \in closes : c.id /= hWait.id
       /\ \A i \in 1..Len(lockQ) : ~(lockQ[i].k = "close" /\ lockQ[i].id = hWait.id)

Init ==
    /\ cOpen = FALSE /\ cEp = 0 /\ cVer = 0 /\ cCfg = 0
    /\ msgs = <<>>
    /\ shown = [kind |-> "none", ep |-> 0, ver |-> 0, txt |-> NoTxt, cfg |-> 0]
    /\ clearedEp = 0 /\ seenEp = 0
    /\ docs = NoDoc /\ ws = NoWs /\ cfg = 0 /\ nextRun = 1 /\ debounce = FALSE
    /\ runs = {} /\ closes = {} /\ closing = NoTxt /\ lockQ = <<>> /\ hPhase = "idle" /\ hChange = NoTxt /\ hWait = NoWait

-----------------------------------------------------------------------------
(* Client: the editor sends a notification *)

\* textDocument/didOpen
ClientOpen ==
    /\ ~cOpen /\ cEp < MaxOpens
    /\ cOpen' = TRUE /\ cEp' = cEp + 1 /\ cVer' = OpenVersion
    /\ msgs' = Append(msgs, [t |-> "open", ep |-> cEp + 1, v |-> OpenVersion])
    /\ UNCHANGED <<cCfg, shown, clearedEp, seenEp, server>>

\* textDocument/didChange
ClientChange ==
    /\ cOpen /\ cVer < MaxVersion
    /\ cVer' = cVer + 1
    /\ msgs' = Append(msgs, [t |-> "change", ep |-> cEp, v |-> cVer + 1])
    /\ UNCHANGED <<cOpen, cEp, cCfg, shown, clearedEp, seenEp, server>>

\* textDocument/didClose
ClientClose ==
    /\ cOpen
    /\ cOpen' = FALSE
    /\ msgs' = Append(msgs, [t |-> "close", ep |-> cEp, v |-> 0])
    /\ UNCHANGED <<cEp, cVer, cCfg, shown, clearedEp, seenEp, server>>

\* workspace/didChangeConfiguration
ClientConfig ==
    /\ cCfg < MaxCfg
    /\ cCfg' = cCfg + 1
    /\ msgs' = Append(msgs, [t |-> "config", ep |-> 0, v |-> 0])
    /\ UNCHANGED <<cOpen, cEp, cVer, shown, clearedEp, seenEp, server>>

-----------------------------------------------------------------------------
(* Server: the synchronous prefix of each notification handler *)

CanReceive ==
    /\ msgs /= <<>>
    /\ hPhase = "idle"
    /\ ConcurrentHandlers \/ HandlerDone

\* did_open: workspace.open_file, insert_document, update_diagnostics up to spawn_blocking.
RecvOpen(m) ==
    /\ ws' = [ep |-> m.ep, ver |-> m.v]
    /\ docs' = [ep |-> m.ep, ver |-> m.v, pub |-> 0]
    /\ runs' = runs \cup {[id |-> nextRun, d |-> <<m.ep, m.v>>, st |-> "compute",
                           rv |-> 0, rt |-> NoTxt, rc |-> 0]}
    /\ nextRun' = nextRun + 1
    /\ hWait' = [k |-> "run", id |-> nextRun]
    /\ UNCHANGED <<cfg, debounce, closes, closing, lockQ, hPhase, hChange>>

\* did_change, first write: insert_document (the workspace follows in ChangeWorkspace).
RecvChange(m) ==
    /\ docs' = [ep |-> m.ep, ver |-> m.v, pub |-> 0]
    /\ hPhase' = "change" /\ hChange' = <<m.ep, m.v>>
    /\ hWait' = NoWait
    /\ UNCHANGED <<ws, cfg, nextRun, debounce, runs, closes, closing, lockQ>>

\* did_close: cancel_pending_diagnostics, workspace.close_file, then close_document up to
\* the publishing lock: it removes the document (#1489; before, it captured the open Arc) and,
\* with #1496, records it in Session::closing, or returns at once if there is none. Taking the
\* lock can return Pending before it queues, when the task's coop budget is spent (and under
\* `testing` at AwaitPoint::Close), so queueing is a step of its own: CloseQueue.
RecvClose(m) ==
    /\ debounce' = FALSE
    /\ ws' = NoWs
    /\ IF ClearsOnce /\ docs.ep = 0
       THEN /\ hWait' = NoWait
            /\ UNCHANGED <<docs, closes, closing>>
       ELSE /\ docs' = IF CloseForgetsFirst THEN NoDoc ELSE docs
            /\ closing' = IF ClearsOnce THEN <<docs.ep, docs.ver>> ELSE closing
            /\ closes' = closes \cup {[id |-> m.ep, d |-> <<docs.ep, docs.ver>>]}
            /\ hWait' = [k |-> "close", id |-> m.ep]
    /\ UNCHANGED <<cfg, nextRun, runs, lockQ, hPhase, hChange>>

\* didChangeConfiguration -> set_client_overrides: new settings, then
\* update_all_diagnostics starts a run for every open document.
RecvConfig ==
    /\ cfg' = cfg + 1
    /\ StartRun
    /\ hWait' = RunWait
    /\ UNCHANGED <<ws, docs, debounce, closes, closing, lockQ, hPhase, hChange>>

\* The transport (tower-lsp-server's Server::serve) starts the handler of the next message.
Receive ==
    /\ CanReceive
    /\ LET m == Head(msgs) IN
       /\ msgs' = Tail(msgs)
       /\ CASE m.t = "open"   -> RecvOpen(m)
            [] m.t = "change" -> RecvChange(m)
            [] m.t = "close"  -> RecvClose(m)
            [] m.t = "config" -> RecvConfig
    /\ UNCHANGED <<cOpen, cEp, cVer, cCfg, shown, clearedEp, seenEp>>

\* did_change, second write: workspace.change_file, schedule_diagnostics (aborts the
\* pending task and spawns a new one).
ChangeWorkspace ==
    /\ hPhase = "change"
    /\ ws' = [ep |-> hChange[1], ver |-> hChange[2]]
    /\ debounce' = TRUE
    /\ hPhase' = "idle" /\ hChange' = NoTxt
    /\ UNCHANGED <<client, docs, cfg, nextRun, runs, closes, closing, lockQ, hWait>>

-----------------------------------------------------------------------------
(* Server: spawned and suspended work *)

\* schedule_diagnostics's task: the debounce expired, the task removes its entry (it
\* can't be aborted after that) and calls update_diagnostics.
DebounceFire ==
    /\ debounce
    /\ debounce' = FALSE
    /\ StartRun
    /\ UNCHANGED <<client, docs, ws, cfg, closes, closing, lockQ, hPhase, hChange, hWait>>

\* pull_file_diagnostics on the blocking pool: reads the workspace's text and the
\* settings. A closed file is Err(NotFound) and the run ends.
Compute(r) ==
    /\ r.st = "compute"
    /\ runs' = IF ws.ep = 0 THEN runs \ {r}
               ELSE (runs \ {r}) \cup {[r EXCEPT !.st = "computed", !.rv = ws.ver,
                                                 !.rt = <<ws.ep, ws.ver>>, !.rc = cfg]}
    /\ UNCHANGED <<client, docs, ws, cfg, nextRun, debounce, closes, closing, lockQ, hPhase,
                   hChange, hWait>>

\* The unlocked checks after the analysis (result.version, is_current_document), then
\* publish_run takes the lock: at once if it is free (and does its check), else queues.
Arrive(r) ==
    /\ r.st = "computed"
    /\ runs' = runs \ {r}
    /\ LET ok  == /\ ResultVersionCheck => r.rv = r.d[2]
                  /\ CheckBeforePublish => IsCurrent(r.d)
           pay == [kind |-> "diags", ep |-> r.d[1], ver |-> r.d[2], txt |-> r.rt, cfg |-> r.rc]
           tok == [k |-> "run", id |-> r.id, d |-> r.d, st |-> "in", pay |-> pay]
       IN IF ~ok THEN UNCHANGED <<docs, lockQ>>
          ELSE IF LockPublish /\ lockQ /= <<>>
          THEN /\ lockQ' = Append(lockQ, tok)
               /\ UNCHANGED docs
          ELSE /\ docs' = DocsAfterCheck(r.id, r.d)
               /\ lockQ' = IF RunPasses(r.id, r.d)
                           THEN Append(lockQ, [tok EXCEPT !.st = "send"]) ELSE lockQ
    /\ UNCHANGED <<client, ws, cfg, nextRun, debounce, closes, closing, hPhase, hChange, hWait>>

\* close_document's check under the lock. #1489: any document stored under the URL was opened
\* again, and the close returns without publishing; #1496: so does a close that is no longer the
\* newest of the URL in Session::closing. #1477 alone: the close removes its document here unless
\* a reopen replaced it.
CloseClears(t) ==
    IF CloseForgetsFirst
    THEN /\ ClearsOnce => closing = t.d
         /\ CloseKeepsReopened => docs.ep = 0
    ELSE ~(CloseKeepsReopened /\ docs.ep /= 0 /\ <<docs.ep, docs.ver>> /= t.d)

DocsAfterClose(t) == IF ~CloseForgetsFirst /\ CloseClears(t) THEN NoDoc ELSE docs

\* The newest close takes its entry out of Session::closing, whether it clears or not.
ClosingAfterClose(t) == IF ClearsOnce /\ closing = t.d THEN NoTxt ELSE closing

\* close_document's lock(): it queues for Session::publishing, or takes the lock if it is free
\* and does its locked check at once.
CloseQueue(c) ==
    /\ closes' = closes \ {c}
    /\ LET t == [k |-> "close", id |-> c.id, d |-> c.d, st |-> "in", pay |-> Cleared(c.id)] IN
       IF LockPublish /\ lockQ /= <<>>
       THEN /\ lockQ' = Append(lockQ, t)
            /\ UNCHANGED <<docs, closing>>
       ELSE /\ docs' = DocsAfterClose(t)
            /\ closing' = ClosingAfterClose(t)
            /\ lockQ' = IF CloseClears(t) THEN Append(lockQ, [t EXCEPT !.st = "send"]) ELSE lockQ
    /\ UNCHANGED <<client, ws, cfg, nextRun, debounce, runs, hPhase, hChange, hWait>>

\* A queued lock user got the lock (FIFO hand-over) and runs its locked check: publish_run's
\* is_current_document && publishes_run, or close_document's check (CloseClears).
LockedStep(i) ==
    /\ i \in 1..Len(lockQ)
    /\ LockPublish => i = 1
    /\ lockQ[i].st = "in"
    /\ LET t == lockQ[i] IN
       IF t.k = "close"
       THEN /\ docs' = DocsAfterClose(t)
            /\ closing' = ClosingAfterClose(t)
            /\ lockQ' = IF CloseClears(t) THEN [lockQ EXCEPT ![i].st = "send"]
                        ELSE Remove(lockQ, i)
       ELSE /\ docs' = DocsAfterCheck(t.id, t.d)
            /\ lockQ' = IF RunPasses(t.id, t.d) THEN [lockQ EXCEPT ![i].st = "send"]
                        ELSE Remove(lockQ, i)
            /\ UNCHANGED closing
    /\ UNCHANGED <<client, ws, cfg, nextRun, debounce, runs, closes, hPhase, hChange, hWait>>

\* Session::publish_diagnostics(..).await completes; the lock is released.
Send(i) ==
    /\ i \in 1..Len(lockQ)
    /\ LockPublish => i = 1
    /\ lockQ[i].st = "send"
    /\ shown' = lockQ[i].pay
    /\ clearedEp' = IF lockQ[i].k = "close" THEN Max(clearedEp, lockQ[i].pay.ep) ELSE clearedEp
    /\ seenEp' = Max(seenEp, lockQ[i].pay.ep)
    /\ lockQ' = Remove(lockQ, i)
    /\ UNCHANGED <<cOpen, cEp, cVer, cCfg, msgs, docs, ws, cfg, nextRun,
                   debounce, runs, closes, closing, hPhase, hChange, hWait>>

ClientNext == ClientOpen \/ ClientChange \/ ClientClose \/ ClientConfig

\* Named, so that a trace (everystate conform) can say which step it logged.
RunCompute == \E r \in runs : Compute(r)
RunArrive  == \E r \in runs : Arrive(r)
CloseLock  == \E c \in closes : CloseQueue(c)
LockStep   == \E i \in 1..Len(lockQ) : LockedStep(i)
Publish    == \E i \in 1..Len(lockQ) : Send(i)

ServerNext ==
    \/ Receive
    \/ ChangeWorkspace
    \/ DebounceFire
    \/ RunCompute
    \/ RunArrive
    \/ CloseLock
    \/ LockStep
    \/ Publish

Next == ClientNext \/ ServerNext

\* The server's work is finite, so weak fairness on all of it drives it to quiescence.
Spec == Init /\ [][Next]_vars /\ WF_vars(ServerNext)

-----------------------------------------------------------------------------
(* Properties *)

TypeOK ==
    /\ cOpen \in BOOLEAN /\ cEp \in 0..MaxOpens /\ cVer \in 0..MaxVersion
    /\ shown.kind \in {"none", "diags", "cleared"}
    /\ hPhase \in {"idle", "change"}
    /\ debounce \in BOOLEAN

\* (I0) The diagnostics carry the version of the text they were computed from
\* (otherwise their ranges are in another text's line index: #1266 fix 1).
DiagnosticsMatchTheirText ==
    shown.kind = "diags" => shown.txt = <<shown.ep, shown.ver>>

\* (I2) Nothing is published for an open-time after the server cleared it on its close.
NoDiagnosticsAfterClose ==
    shown.kind = "diags" => shown.ep > clearedEp

\* (I4) A clear follows only the newest close: the client never receives the clear of an
\* open after a publish of a later one, which it would take as a second clear of that one (#1496).
ClearsOncePerClose ==
    shown.kind = "cleared" => shown.ep = seenEp

\* (I1) Within one open-time the published version never decreases.
Monotonic ==
    [][ (shown.kind = "diags" /\ shown'.kind = "diags" /\ shown'.ep = shown.ep)
          => shown'.ver >= shown.ver ]_shown

\* (I3) The session holds no document whose file the workspace closed: a request that finds
\* its document current reads the file (#1489; with #1487, a handler that fails on a closed
\* file answers ContentModified only if its document is no longer current).
NoDocumentWithoutItsFile ==
    docs.ep /= 0 => ws.ep = docs.ep

\* What a fresh server would show the client.
Converged ==
    IF cOpen
    THEN shown = [kind |-> "diags", ep |-> cEp, ver |-> cVer, txt |-> <<cEp, cVer>>, cfg |-> cCfg]
    ELSE clearedEp = cEp /\ shown.kind /= "diags"

\* (L1) Once the client stops, the client's diagnostics end up those of a fresh server.
EventuallyConverged == <>[]Converged
=============================================================================

---------------------------- MODULE LspDiagnostics ----------------------------
(***************************************************************************)
(* The document -> diagnostics pipeline of pgls_lsp, for ONE document URL. *)
(* README.md says what is left out, the bounds, and how to check it.      *)
(*                                                                         *)
(* Code: session_state.rs  SessionState::step, one action per event:      *)
(*   Receive(open|change|close|config)  Event::DidOpen|DidChange|DidClose  *)
(*                                      |Refresh                           *)
(*   DebounceFire  Event::Debounced                                        *)
(*   RunCompute    Analyse::execute on the blocking pool                   *)
(*   RunArrive     Event::Analysed                                         *)
(*   Publish       the Send in flight reaches the client, Event::Sent      *)
(* One task steps the state, with the messages in the order the client    *)
(* sent them (Session::send). A step applies its workspace writes before  *)
(* the next one.                                                           *)
(*                                                                         *)
(* Identity: every state of the document has a generation (gen), and a    *)
(* ghost ep, the how-manyth time the client opened it.                     *)
(*                                                                         *)
(* The flags switch on the rules that stand for the guards the code       *)
(* acquired over time, so each historic bug is one .cfg that turns one or *)
(* two of them off:                                                        *)
(*   CurrentRunOnly     #1420 Analysed: only the slot's current run        *)
(*   OpenCheck          #760  Analysed: drop if the document is closed     *)
(*   GenerationCheck    #1008 Analysed: compare gens; FALSE = versions     *)
(*   ResultVersionCheck #1266 fix 1: Analyse::execute drops a result of    *)
(*                      another version                                    *)
(*   WritesInStep       #1266 fix 1, #1489: the workspace's document       *)
(*                      changes in the step of the event; FALSE = in a     *)
(*                      later step (ApplyWrite)                            *)
(*   OnePublish         #1266 fix 2, #1477, #1496: one publish in flight,  *)
(*                      in the order the steps decided; FALSE = each is    *)
(*                      sent at once, and they arrive in any order         *)
(***************************************************************************)
EXTENDS Naturals, Sequences

CONSTANTS
    MaxVersion,        \* highest client version of one open
    OpenVersion,       \* version a didOpen carries (the same on every reopen)
    MaxOpens,          \* how many times the client opens the document
    MaxCfg,            \* how many configuration changes the client sends
    CurrentRunOnly, OpenCheck, GenerationCheck, ResultVersionCheck, WritesInStep, OnePublish

VARIABLES
    \* ---- client ----
    cOpen,        \* the client has the document open
    cEp,          \* how many times it opened it (ghost epoch of the open one)
    cVer,         \* its current version
    cCfg,         \* configuration changes it sent
    msgs,         \* messages sent, not yet stepped (FIFO, Session::send)
    shown,        \* the last publishDiagnostics the client received
    clearedEp,    \* ghost: the newest open whose close cleared the diagnostics it shows
    seenEp,       \* ghost: the newest open the client received a publish of
    \* ---- SessionState: the slot of the URL ----
    open,         \* Slot::open
    doc,          \* Slot::doc: [gen, ep, ver]
    run,          \* Slot::run: [id, gen]; id = 0: none
    wanted,       \* Slot::wanted /= None: a debounce is pending
    pending,      \* Slot::pending, NoPub: none
    nextGen,      \* SessionState::next_generation
    nextRun,      \* SessionState::next_run
    \* ---- effects in flight ----
    runs,         \* Analyse effects: [id, gen, ver, st, rt, rc]
    flight,       \* Send effects: payloads, oldest first (one at most with OnePublish)
    writes,       \* workspace writes not applied yet (only without WritesInStep)
    \* ---- the workspace ----
    ws,           \* the file: [ep, ver]; ep = 0: closed
    cfg           \* the settings version the workspace analyses with

client == <<cOpen, cEp, cVer, cCfg, msgs, shown, clearedEp, seenEp>>
server == <<open, doc, run, wanted, pending, nextGen, nextRun, runs, flight, writes, ws, cfg>>
vars   == <<client, server>>

NoWs    == [ep |-> 0, ver |-> 0]
NoTxt   == <<0, 0>>
NoRun   == [id |-> 0, gen |-> 0]
NoPub   == [kind |-> "none", ep |-> 0, ver |-> 0, txt |-> NoTxt, cfg |-> 0]
Cleared(e) == [kind |-> "cleared", ep |-> e, ver |-> 0, txt |-> NoTxt, cfg |-> 0]
Max(a, b) == IF a > b THEN a ELSE b
Remove(s, i) == SubSeq(s, 1, i - 1) \o SubSeq(s, i + 1, Len(s))

\* SessionState::publish and kick: p becomes the slot's pending publish (NoPub keeps what
\* waits), and is sent unless a publish is in flight.
Out(p, f) ==
    IF p /= NoPub /\ (~OnePublish \/ f = <<>>)
    THEN [pending |-> NoPub, flight |-> Append(f, p)]
    ELSE [pending |-> p, flight |-> f]

\* The workspace's document becomes w: in the step, or queued for ApplyWrite.
Write(w) ==
    IF WritesInStep
    THEN /\ ws' = w /\ UNCHANGED writes
    ELSE /\ writes' = Append(writes, w) /\ UNCHANGED ws

\* SessionState::start for the document d: a run that replaces the current one.
Start(d) ==
    /\ run' = [id |-> nextRun, gen |-> d.gen]
    /\ runs' = runs \cup {[id |-> nextRun, gen |-> d.gen, ver |-> d.ver, st |-> "compute",
                           rt |-> NoTxt, rc |-> 0]}
    /\ nextRun' = nextRun + 1

Init ==
    /\ cOpen = FALSE /\ cEp = 0 /\ cVer = 0 /\ cCfg = 0
    /\ msgs = <<>>
    /\ shown = NoPub
    /\ clearedEp = 0 /\ seenEp = 0
    /\ open = FALSE /\ doc = [gen |-> 0, ep |-> 0, ver |-> 0] /\ run = NoRun
    /\ wanted = FALSE /\ pending = NoPub /\ nextGen = 1 /\ nextRun = 1
    /\ runs = {} /\ flight = <<>> /\ writes = <<>> /\ ws = NoWs /\ cfg = 0

-----------------------------------------------------------------------------
(* Client: the editor sends a notification *)

ClientOpen ==
    /\ ~cOpen /\ cEp < MaxOpens
    /\ cOpen' = TRUE /\ cEp' = cEp + 1 /\ cVer' = OpenVersion
    /\ msgs' = Append(msgs, [t |-> "open", ep |-> cEp + 1, v |-> OpenVersion])
    /\ UNCHANGED <<cCfg, shown, clearedEp, seenEp, server>>

ClientChange ==
    /\ cOpen /\ cVer < MaxVersion
    /\ cVer' = cVer + 1
    /\ msgs' = Append(msgs, [t |-> "change", ep |-> cEp, v |-> cVer + 1])
    /\ UNCHANGED <<cOpen, cEp, cCfg, shown, clearedEp, seenEp, server>>

ClientClose ==
    /\ cOpen
    /\ cOpen' = FALSE
    /\ msgs' = Append(msgs, [t |-> "close", ep |-> cEp, v |-> 0])
    /\ UNCHANGED <<cEp, cVer, cCfg, shown, clearedEp, seenEp, server>>

\* workspace/didChangeConfiguration: the shell loads the settings, then sends Event::Refresh.
ClientConfig ==
    /\ cCfg < MaxCfg
    /\ cCfg' = cCfg + 1
    /\ msgs' = Append(msgs, [t |-> "config", ep |-> 0, v |-> 0])
    /\ UNCHANGED <<cOpen, cEp, cVer, shown, clearedEp, seenEp, server>>

-----------------------------------------------------------------------------
(* Server: SessionState::step with the next message *)

\* Event::DidOpen. A clear that an earlier close left waiting stays, for the run to replace.
RecvOpen(m) ==
    LET d == [gen |-> nextGen, ep |-> m.ep, ver |-> m.v] IN
    /\ open' = TRUE /\ doc' = d /\ nextGen' = nextGen + 1 /\ wanted' = FALSE
    /\ Write([ep |-> m.ep, ver |-> m.v])
    /\ Start(d)
    /\ UNCHANGED <<pending, flight, cfg>>

\* Event::DidChange. The run stays current until the debounce fires.
RecvChange(m) ==
    /\ doc' = [gen |-> nextGen, ep |-> m.ep, ver |-> m.v] /\ nextGen' = nextGen + 1
    /\ wanted' = TRUE
    /\ Write([ep |-> m.ep, ver |-> m.v])
    /\ UNCHANGED <<open, run, pending, nextRun, runs, flight, cfg>>

\* Event::DidClose. The run stays, and is dropped when it arrives.
RecvClose ==
    LET o == Out(Cleared(doc.ep), flight) IN
    /\ open' = FALSE /\ wanted' = FALSE
    /\ Write(NoWs)
    /\ pending' = o.pending /\ flight' = o.flight
    /\ UNCHANGED <<doc, run, nextGen, nextRun, runs, cfg>>

\* The new settings, then Event::Refresh: a run of the open document.
RecvConfig ==
    /\ cfg' = cfg + 1
    /\ IF open THEN Start(doc) ELSE UNCHANGED <<run, runs, nextRun>>
    /\ UNCHANGED <<open, doc, wanted, pending, nextGen, flight, writes, ws>>

Receive ==
    /\ msgs /= <<>>
    /\ LET m == Head(msgs) IN
       /\ msgs' = Tail(msgs)
       /\ CASE m.t = "open"   -> RecvOpen(m)
            [] m.t = "change" -> RecvChange(m)
            [] m.t = "close"  -> RecvClose
            [] m.t = "config" -> RecvConfig
    /\ UNCHANGED <<cOpen, cEp, cVer, cCfg, shown, clearedEp, seenEp>>

-----------------------------------------------------------------------------
(* Server: the effects complete *)

\* Without WritesInStep: the task applies a write of an earlier step.
ApplyWrite ==
    /\ writes /= <<>>
    /\ ws' = Head(writes) /\ writes' = Tail(writes)
    /\ UNCHANGED <<client, open, doc, run, wanted, pending, nextGen, nextRun, runs, flight, cfg>>

\* Event::Debounced: the debounce of the last change expired.
DebounceFire ==
    /\ wanted
    /\ wanted' = FALSE
    /\ Start(doc)
    /\ UNCHANGED <<client, open, doc, pending, nextGen, flight, writes, ws, cfg>>

\* Analyse::execute: reads the workspace's text and the settings. A closed file fails, and a
\* text of another version is outdated (with ResultVersionCheck); both publish nothing.
Compute(r) ==
    /\ r.st = "compute"
    /\ runs' = (runs \ {r}) \cup
               {[r EXCEPT !.st = "computed",
                          !.rt = IF ws.ep = 0 \/ (ResultVersionCheck /\ ws.ver /= r.ver)
                                 THEN NoTxt ELSE <<ws.ep, ws.ver>>,
                          !.rc = cfg]}
    /\ UNCHANGED <<client, open, doc, run, wanted, pending, nextGen, nextRun, flight, writes, ws,
                   cfg>>

\* Event::Analysed.
Arrive(r) ==
    /\ r.st = "computed"
    /\ runs' = runs \ {r}
    /\ run' = IF run.id = r.id THEN NoRun ELSE run
    /\ LET ok  == /\ CurrentRunOnly => run.id = r.id
                  /\ OpenCheck => open
                  /\ IF GenerationCheck THEN r.gen = doc.gen ELSE r.ver = doc.ver
                  /\ r.rt /= NoTxt
           pay == [kind |-> "diags", ep |-> doc.ep, ver |-> doc.ver, txt |-> r.rt, cfg |-> r.rc]
           o   == Out(pay, flight)
       IN IF ok THEN pending' = o.pending /\ flight' = o.flight
          ELSE UNCHANGED <<pending, flight>>
    /\ UNCHANGED <<client, open, doc, wanted, nextGen, nextRun, writes, ws, cfg>>

\* A Send reaches the client, then Event::Sent sends what waits.
Send(i) ==
    /\ i \in 1..Len(flight)
    /\ OnePublish => i = 1
    /\ LET p == flight[i]
           o == Out(pending, Remove(flight, i))
       IN /\ shown' = p
          /\ clearedEp' = IF p.kind = "cleared" THEN Max(clearedEp, p.ep) ELSE clearedEp
          /\ seenEp' = Max(seenEp, p.ep)
          /\ pending' = o.pending /\ flight' = o.flight
    /\ UNCHANGED <<cOpen, cEp, cVer, cCfg, msgs, open, doc, run, wanted, nextGen, nextRun, runs,
                   writes, ws, cfg>>

ClientNext == ClientOpen \/ ClientChange \/ ClientClose \/ ClientConfig

\* Named, so that a trace (everystate conform) can say which step it logged.
RunCompute == \E r \in runs : Compute(r)
RunArrive  == \E r \in runs : Arrive(r)
Publish    == \E i \in 1..Len(flight) : Send(i)

ServerNext ==
    \/ Receive
    \/ ApplyWrite
    \/ DebounceFire
    \/ RunCompute
    \/ RunArrive
    \/ Publish

Next == ClientNext \/ ServerNext

\* The server's work is finite, so weak fairness on all of it drives it to quiescence.
Spec == Init /\ [][Next]_vars /\ WF_vars(ServerNext)

-----------------------------------------------------------------------------
(* Properties *)

TypeOK ==
    /\ cOpen \in BOOLEAN /\ cEp \in 0..MaxOpens /\ cVer \in 0..MaxVersion
    /\ shown.kind \in {"none", "diags", "cleared"}
    /\ open \in BOOLEAN /\ wanted \in BOOLEAN
    /\ OnePublish => Len(flight) <= 1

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

\* (I3) The workspace has the text of the document exactly while it is open, so a request on a
\* snapshot reads that text, and a closed document has no file (#1489, #1487).
NoDocumentWithoutItsFile ==
    IF open THEN ws = [ep |-> doc.ep, ver |-> doc.ver] ELSE ws.ep = 0

\* What a fresh server would show the client.
Converged ==
    IF cOpen
    THEN shown = [kind |-> "diags", ep |-> cEp, ver |-> cVer, txt |-> <<cEp, cVer>>, cfg |-> cCfg]
    ELSE clearedEp = cEp /\ shown.kind /= "diags"

\* (L1) Once the client stops, the client's diagnostics end up those of a fresh server.
EventuallyConverged == <>[]Converged
=============================================================================

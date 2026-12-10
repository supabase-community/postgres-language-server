/**
 * A model test of two clients of one real daemon: each opens, changes and closes files, changes its
 * settings and reads (diagnostics, completions, hover, formatting, content), two at a time. A client's
 * connection is cut, and a client reconnects.
 *
 * Each trial starts a daemon of its own, through `__print_socket` as the client does, on a socket in
 * a directory of the trial (`XDG_CACHE_HOME`, `HOME`), so it never reaches a daemon the user runs.
 * The daemon stops when its last client disconnects. Reads are compared with the same read on a
 * fresh connection to another daemon, given the same files and settings.
 *
 * Run it with `bun run test`, after `cargo build --release -p pgls_cli`, or with `PGLS_BINARY` set.
 */

import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import { assert, choice, expect, host, knownBug, test, type Choice } from "@anomaly/tear/mbt";

import { createWorkspaceWithBinary } from "../src";
import { Transport } from "../src/transport";
import {
  type PartialConfiguration,
  type ProjectKey,
  type Workspace,
  createWorkspace,
} from "../src/workspace";

const binary =
  process.env.PGLS_BINARY ??
  resolve(import.meta.dir, "../../../../target/release/postgres-language-server");

// The daemon reads the database settings from the environment; these tests have no database.
for (const key of Object.keys(process.env)) {
  if (key === "DATABASE_URL" || key.startsWith("PG")) delete process.env[key];
}

const clients = ["a", "b"] as const;
type ClientName = (typeof clients)[number];

// Both clients use the same names, so that a file of one that leaks into the other shows.
const paths = ["a.sql", "b.sql"];

const texts = [
  "",
  "select é from users;\nselect 1 from",
  "alter table users drop column email;",
  "select id, email from users where name = 'ü';",
  "create function f() returns int language plpgsql as $$ begin return 1; end $$;",
];

// Formatting is off by default, and then formats nothing without reading the file.
const configurations: PartialConfiguration[] = [
  { format: { enabled: true } },
  {
    format: { enabled: true },
    linter: { rules: { banDropColumn: "off" } },
  } as PartialConfiguration,
];

type Read = "diagnostics" | "completions" | "hover" | "formatting" | "content";
// Where a read at a position points: the start, the end, past the end, and inside a multi-byte
// character when the text has one.
type At = "start" | "end" | "past" | "insideChar";

type Act =
  | { op: "open"; client: ClientName; path: string; text: number }
  | { op: "change"; client: ClientName; path: string; text: number }
  | { op: "close"; client: ClientName; path: string }
  | { op: "configure"; client: ClientName; configuration: number }
  | { op: "read"; client: ClientName; read: Read; path: string; at: At }
  | { op: "cut"; client: ClientName }
  | { op: "reconnect"; client: ClientName };

/** What a client told its workspace: the text and version of each open file, and its settings. */
interface Inputs {
  files: Record<string, { text: string; version: number }>;
  configuration: number;
}

type Outcome = { value: unknown } | { error: string };

interface Call {
  client: ClientName;
  /** The client's connection the call went over, counting reconnects. */
  connection: number;
  action: Act;
  /** The inputs when the call was sent. */
  inputs: Inputs;
  position?: number;
  outcome?: Outcome;
  /** The same read on a fresh workspace with the same inputs. */
  fresh?: Outcome;
}

interface ClientSnap {
  connection: number;
  connected: boolean;
  inputs: Inputs;
}

interface Snap {
  clients: Record<ClientName, ClientSnap>;
  calls: Call[];
  /** How many daemons of the trial run, or null where that can't be seen. */
  daemons: number | null;
}

const encoder = new TextEncoder();

function byteLength(text: string): number {
  return encoder.encode(text).length;
}

function positionOf(text: string, at: At): number {
  switch (at) {
    case "start":
      return 0;
    case "end":
      return byteLength(text);
    case "past":
      return byteLength(text) + 1;
    case "insideChar": {
      const chars = [...text];
      const i = chars.findIndex((c) => byteLength(c) > 1);
      return i < 0 ? 0 : byteLength(chars.slice(0, i).join("")) + 1;
    }
  }
}

async function outcomeOf(run: () => Promise<unknown>): Promise<Outcome> {
  try {
    return { value: (await run()) ?? null };
  } catch (error) {
    return {
      error:
        error instanceof Error
          ? error.message
          : ((error as { message?: string }).message ?? JSON.stringify(error)),
    };
  }
}

function pgPath(path: string) {
  return { path, was_written: false };
}

function read(
  workspace: Workspace,
  project_key: ProjectKey,
  kind: Read,
  path: string,
  position: number,
): Promise<unknown> {
  const params = { project_key, path: pgPath(path) };
  switch (kind) {
    case "diagnostics":
      return workspace.pullFileDiagnostics({
        ...params,
        categories: [],
        max_diagnostics: 100,
        only: [],
        skip: [],
      });
    case "completions":
      return workspace.getCompletions({ ...params, position });
    case "hover":
      return workspace.onHover({ ...params, position });
    case "formatting":
      return workspace.pullFileFormatting(params);
    case "content":
      return workspace.getFileContent(params);
  }
}

function configure(workspace: Workspace, project_key: ProjectKey, configuration: number) {
  return workspace.updateSettings({
    project_key,
    configuration: configurations[configuration],
    gitignore_matches: [],
    replace: true,
  });
}

/**
 * The daemons started with `dir` as their cache, from `/proc`: Linux only, null elsewhere. The
 * daemon is a process of its own session, so this is the only way to see one whose socket is gone.
 */
function daemonsOf(dir: string): number[] | null {
  if (process.platform !== "linux") return null;
  const env = `XDG_CACHE_HOME=${dir}`;
  return readdirSync("/proc")
    .filter((pid) => /^\d+$/.test(pid))
    .filter((pid) => {
      try {
        return (
          readFileSync(`/proc/${pid}/cmdline`, "utf-8").includes("__run_server") &&
          readFileSync(`/proc/${pid}/environ`, "utf-8").split("\0").includes(env)
        );
      } catch {
        // The process ended, or isn't ours.
        return false;
      }
    })
    .map(Number);
}

function sleep(ms: number) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** A directory of its own for a daemon, whose socket goes in it. */
function daemonEnv(): { dir: string; env: NodeJS.ProcessEnv } {
  const dir = mkdtempSync(join(tmpdir(), "pgls-daemon-"));
  return { dir, env: { ...process.env, XDG_CACHE_HOME: dir, HOME: dir } };
}

/**
 * A daemon for the fresh reads, started once: each read connects to it again, and a connection
 * gets a workspace of its own. The first connection stays open, so that the daemon runs until
 * this process ends.
 */
let freshDaemon: Promise<string> | null = null;
// The fresh reads, by inputs and read. Kept across trials: they don't change.
const freshReads = new Map<string, Outcome>();

async function connectFresh(socketPath: string): Promise<Workspace> {
  const socket = connect(socketPath);
  await new Promise((resolve, reject) => {
    socket.once("error", reject);
    socket.once("ready", resolve);
  });
  const transport = new Transport(socket);
  await transport.request("initialize", { capabilities: {}, client_info: { name: "fresh" } });
  return createWorkspace(transport);
}

async function freshRead(inputs: Inputs, kind: Read, path: string, position: number) {
  const key = JSON.stringify([inputs, kind, path, position]);
  const known = freshReads.get(key);
  if (known) return known;
  freshDaemon ??= (async () => {
    // As `createSocket` does, but with an environment of its own. The daemon inherits the
    // command's stdout, so its end is the command's exit, not the end of its output.
    const { dir, env } = daemonEnv();
    process.on("exit", () => rmSync(dir, { recursive: true, force: true }));
    const command = spawn(binary, ["__print_socket"], { env });
    let socketPath = "";
    command.stdout.on("data", (data) => (socketPath += data.toString("utf-8")));
    await new Promise((resolve) => command.on("exit", resolve));
    socketPath = socketPath.trimEnd();
    await connectFresh(socketPath);
    return socketPath;
  })();
  const workspace = await connectFresh(await freshDaemon);
  const project_key = await workspace.registerProjectFolder({});
  await configure(workspace, project_key, inputs.configuration);
  for (const [file, { text, version }] of Object.entries(inputs.files).toSorted()) {
    await workspace.openFile({ project_key, path: pgPath(file), content: text, version });
  }
  const outcome = await outcomeOf(() => read(workspace, project_key, kind, path, position));
  workspace.destroy();
  freshReads.set(key, outcome);
  return outcome;
}

class Client {
  connection = 0;
  connected = false;
  connecting = false;
  workspace: Workspace | null = null;
  project_key: ProjectKey | null = null;
  inputs: Inputs = { files: {}, configuration: 0 };
  /** The client's calls run one after another, as a client awaits each one. */
  private queue: Promise<unknown> = Promise.resolve();

  constructor(readonly name: ClientName) {}

  async connect() {
    this.connection += 1;
    this.inputs = { files: {}, configuration: 0 };
    this.queue = Promise.resolve();
    this.connecting = true;
    try {
      // `createWorkspaceWithBinary` starts `__print_socket` with this process's environment.
      this.workspace = await createWorkspaceWithBinary(binary);
      this.project_key = await this.workspace.registerProjectFolder({});
      await configure(this.workspace, this.project_key, 0);
      this.connected = true;
    } finally {
      this.connecting = false;
    }
  }

  cut() {
    this.connected = false;
    this.workspace?.destroy();
  }

  enqueue(run: () => Promise<void>) {
    this.queue = this.queue.then(run);
  }
}

class App {
  readonly dir: string;
  readonly clients = { a: new Client("a"), b: new Client("b") };
  readonly calls: Call[] = [];
  /** Calls that haven't settled. */
  readonly pending = new Set<Promise<unknown>>();

  constructor() {
    const { dir, env } = daemonEnv();
    this.dir = dir;
    Object.assign(process.env, env);
  }

  async open() {
    for (const client of Object.values(this.clients)) await client.connect();
    return this;
  }

  act(action: Act): null {
    const client = this.clients[action.client];
    if (action.op === "cut") {
      client.cut();
      return null;
    }
    if (action.op === "reconnect") {
      // A round may draw a client's reconnect twice.
      if (client.connected || client.connecting) return null;
      const call: Call = {
        client: client.name,
        connection: client.connection + 1,
        action,
        inputs: { files: {}, configuration: 0 },
      };
      this.calls.push(call);
      this.track(outcomeOf(() => client.connect()).then((outcome) => (call.outcome = outcome)));
      return null;
    }
    // Choices only offer a cut client a reconnect; a round may draw both.
    if (!client.connected) return null;
    const call: Call = {
      client: client.name,
      connection: client.connection,
      action,
      inputs: structuredClone(client.inputs),
    };
    this.calls.push(call);
    const { workspace, project_key } = client as { workspace: Workspace; project_key: ProjectKey };
    let settled!: () => void;
    this.track(new Promise<void>((resolve) => (settled = resolve)));
    client.enqueue(async () => {
      call.inputs = structuredClone(client.inputs);
      const outcome = await outcomeOf(() => this.perform(client, workspace, project_key, call));
      if (action.op === "read" && call.inputs.files[action.path]) {
        call.fresh = await freshRead(call.inputs, action.read, action.path, call.position ?? 0);
      }
      call.outcome = outcome;
      settled();
    });
    return null;
  }

  private perform(
    client: Client,
    workspace: Workspace,
    project_key: ProjectKey,
    call: Call,
  ): Promise<unknown> {
    const action = call.action;
    const { files } = client.inputs;
    switch (action.op) {
      case "open":
        files[action.path] = { text: texts[action.text], version: 0 };
        return workspace.openFile({
          project_key,
          path: pgPath(action.path),
          content: texts[action.text],
          version: 0,
        });
      case "change": {
        // A change of a file that isn't open opens it.
        const version = (files[action.path]?.version ?? 0) + 1;
        files[action.path] = { text: texts[action.text], version };
        return workspace.changeFile({
          project_key,
          path: pgPath(action.path),
          content: texts[action.text],
          version,
        });
      }
      case "close":
        delete files[action.path];
        return workspace.closeFile({ project_key, path: pgPath(action.path) });
      case "configure":
        client.inputs.configuration = action.configuration;
        return configure(workspace, project_key, action.configuration);
      case "read":
        call.position = positionOf(files[action.path]?.text ?? "", action.at);
        return read(workspace, project_key, action.read, action.path, call.position);
      default:
        throw new Error(`not a call: ${action.op}`);
    }
  }

  private track(promise: Promise<unknown>) {
    const tracked = promise.catch(() => {}).finally(() => this.pending.delete(tracked));
    this.pending.add(tracked);
  }

  /** How many daemons may run: one while a client is connected, none once all are cut. */
  expectedDaemons(): number {
    return Object.values(this.clients).some((c) => c.connected) ? 1 : 0;
  }

  /**
   * Waits until every call has settled, and the fresh reads too, and until a daemon that should
   * stop has stopped, or until a deadline.
   */
  async settle() {
    const deadline = performance.now() + 5000;
    while (this.pending.size > 0 && performance.now() < deadline) {
      await Promise.race([Promise.all(this.pending), sleep(deadline - performance.now())]);
    }
    while (
      (daemonsOf(this.dir)?.length ?? 0) > this.expectedDaemons() &&
      performance.now() < deadline
    ) {
      await sleep(50);
    }
  }

  async close() {
    for (const client of Object.values(this.clients)) client.cut();
    // A daemon that doesn't stop must not outlive the trial.
    for (const pid of daemonsOf(this.dir) ?? []) {
      try {
        process.kill(pid);
      } catch {
        // It stopped since.
      }
    }
    rmSync(this.dir, { recursive: true, force: true });
  }
}

const daemonHost = host<App, Act, null, Snap>({
  open: () => new App().open(),
  act: (app, action) => app.act(action),
  settle: (app) => app.settle(),
  observe: (app) => ({
    clients: Object.fromEntries(
      Object.values(app.clients).map((c) => [
        c.name,
        { connection: c.connection, connected: c.connected, inputs: structuredClone(c.inputs) },
      ]),
    ) as Record<ClientName, ClientSnap>,
    calls: app.calls.map((call) => structuredClone(call)),
    daemons: daemonsOf(app.dir)?.length ?? null,
  }),
  close: (app) => app.close(),
});

/** The byte ranges in a read's result: the spans of its diagnostics. */
function spansOf(kind: Read, value: unknown): [number, number][] {
  if (kind !== "diagnostics" && kind !== "formatting") return [];
  const { diagnostics } = value as { diagnostics: { location: { span?: [number, number] } }[] };
  return diagnostics.flatMap((d) => (d.location.span ? [d.location.span] : []));
}

/** What a read's result must leave out: the content's generation, unique to each workspace. */
function comparable(outcome: Outcome | undefined): unknown {
  return JSON.parse(JSON.stringify(outcome ?? null), (key, value) =>
    key === "generation" ? undefined : value,
  );
}

export default test<Act, undefined, { daemon: typeof daemonHost }>({
  id: "daemon",
  maxSteps: 12,
  concurrency: 2,
  hosts: { daemon: daemonHost },
  choices(w): Choice<Act>[] {
    const out: Choice<Act>[] = [];
    for (const client of clients) {
      const { connected } = w.snapshots.daemon.clients[client];
      if (!connected) {
        out.push(choice<Act>({ op: "reconnect", client }, 4));
        continue;
      }
      for (const path of paths) {
        out.push(choice<Act>({ op: "open", client, path, text: 1 }));
        out.push(choice<Act>({ op: "change", client, path, text: 0 }));
        out.push(choice<Act>({ op: "change", client, path, text: 2 }));
        out.push(choice<Act>({ op: "change", client, path, text: 3 }));
        out.push(choice<Act>({ op: "change", client, path, text: 4 }));
        out.push(choice<Act>({ op: "close", client, path }));
        for (const kind of ["diagnostics", "formatting", "content"] as const) {
          out.push(choice<Act>({ op: "read", client, read: kind, path, at: "start" }, 2));
        }
        for (const kind of ["completions", "hover"] as const) {
          for (const at of ["start", "end", "past", "insideChar"] as const) {
            out.push(choice<Act>({ op: "read", client, read: kind, path, at }));
          }
        }
      }
      out.push(choice<Act>({ op: "configure", client, configuration: 1 }));
      out.push(choice<Act>({ op: "configure", client, configuration: 0 }));
      out.push(choice<Act>({ op: "cut", client }));
    }
    return out;
  },
  act(w, action) {
    w.hosts.daemon.send(action);
  },
  check(w) {
    const { clients: snaps, calls, daemons } = w.snapshots.daemon;
    if (daemons !== null) {
      const connected = clients.some((c) => snaps[c].connected);
      if (daemons > 1) knownBug("concurrent-starts-orphan-a-daemon", { issue: "#1727" });
      expect(daemons, "one-daemon-while-connected").toEqual(connected ? 1 : 0);
    }
    for (const call of calls) {
      const client = snaps[call.client];
      const cut = client.connection !== call.connection || !client.connected;
      if (call.outcome === undefined) {
        if (cut) knownBug("pending-requests-hang-after-close", { issue: "#1724" });
        assert(false, "every-request-settles", JSON.stringify(call.action));
      }
      const { action, inputs, outcome } = call as Required<Call>;
      if (action.op === "reconnect") {
        assert("value" in outcome, "reconnect-succeeds", JSON.stringify(outcome));
        continue;
      }
      if (cut) continue;
      const open = action.op !== "configure" && inputs.files[action.path] !== undefined;
      if (action.op === "read") {
        if (!open) {
          assert("error" in outcome, "read-of-closed-file-fails", JSON.stringify(outcome));
          continue;
        }
        if (action.at === "start" || action.at === "end") {
          assert("value" in outcome, "valid-read-succeeds", JSON.stringify(outcome));
        }
        expect(comparable(outcome), "same-as-fresh-daemon").toEqual(comparable(call.fresh));
        if ("value" in outcome) {
          const length = byteLength(inputs.files[action.path].text);
          for (const [start, end] of spansOf(action.read, outcome.value)) {
            assert(
              start >= 0 && start <= end && end <= length,
              "span-inside-text",
              `[${start}, ${end}] in ${length} bytes`,
            );
          }
          if (action.read === "content") {
            expect(outcome.value, "content-is-the-clients").toEqual(inputs.files[action.path].text);
          }
        }
      } else if (action.op !== "close" || open) {
        assert("value" in outcome, "valid-call-succeeds", JSON.stringify(outcome));
      }
    }
  },
});

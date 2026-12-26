/**
 * A model test of the worker's `onmessage`, with LSP messages arriving before, during and after
 * the module's instantiation.
 *
 * The worker runs in this process: `self` is the global object, and each trial imports a fresh
 * `src/worker.ts`. Run it with `bun run test:tear`, after the WASM build.
 */

import { choice, expect, host, test, type Choice } from "@anomaly/tear/mbt";

import { type Handled, ModuleBoundary, importFresh, settle } from "./module-boundary";

const uri = "file:///test.sql";

// What an LSP client sends, in order. A client may send the next one before it gets a response.
const script = [
  {
    jsonrpc: "2.0",
    id: 1,
    method: "initialize",
    params: { processId: null, rootUri: null, capabilities: {} },
  },
  { jsonrpc: "2.0", method: "initialized", params: {} },
  {
    jsonrpc: "2.0",
    method: "textDocument/didOpen",
    params: { textDocument: { uri, languageId: "sql", version: 1, text: "select 1 from" } },
  },
  {
    jsonrpc: "2.0",
    id: 2,
    method: "textDocument/hover",
    params: { textDocument: { uri }, position: { line: 0, character: 7 } },
  },
  {
    jsonrpc: "2.0",
    method: "textDocument/didChange",
    params: { textDocument: { uri, version: 2 }, contentChanges: [{ text: "select 2;" }] },
  },
  { jsonrpc: "2.0", id: 3, method: "shutdown", params: null },
];

type Act = { op: "send" } | { op: "load"; instance: number };

interface Posted {
  /** How many steps of the warm-up ran before the message. */
  warmUpSteps: number;
  type?: string;
  id?: number;
  error?: { code: number };
}

interface Snap {
  instances: { loaded: boolean; inits: number }[];
  pending: number[];
  sent: number;
  handled: Handled[];
  posted: Posted[];
}

class App {
  readonly boundary = new ModuleBoundary();
  readonly posted: Posted[] = [];
  sent = 0;
  private onmessage!: (event: { data: unknown }) => Promise<void>;

  async open() {
    globalThis.postMessage = (message: Posted) => {
      this.posted.push({ ...message, warmUpSteps: this.boundary.warmUpSteps });
    };
    await importFresh("worker.ts", this.boundary);
    this.onmessage = globalThis.onmessage as never;
    return this;
  }

  send() {
    // A round may draw a second send when one message is left.
    if (this.sent === script.length) return { skipped: true };
    const message = script[this.sent];
    this.sent += 1;
    void this.onmessage({ data: message });
    return { method: message.method };
  }
}

const workerHost = host<App, Act, unknown, Snap>({
  open: () => new App().open(),
  act(app, action) {
    if (action.op === "send") return app.send();
    app.boundary.load(action.instance);
    return null;
  },
  settle: () => settle(),
  observe: (app) => ({
    instances: app.boundary.instances.map((i) => ({ ...i })),
    pending: app.boundary.pending(),
    sent: app.sent,
    handled: [...app.boundary.handled],
    posted: app.posted.map(({ warmUpSteps, type, id, error }) => ({
      warmUpSteps,
      type,
      id,
      error,
    })),
  }),
});

export default test<Act, undefined, { worker: typeof workerHost }>({
  id: "worker",
  maxSteps: 12,
  concurrency: 2,
  hosts: { worker: workerHost },
  choices(w): Choice<Act>[] {
    const { pending, sent } = w.snapshots.worker;
    return [
      ...(sent < script.length ? [choice<Act>({ op: "send" }, 2)] : []),
      ...pending.map((instance) => choice<Act>({ op: "load", instance })),
    ];
  },
  act(w, action) {
    w.hosts.worker.send(action);
  },
  check(w) {
    const { instances, pending, sent, handled, posted } = w.snapshots.worker;
    const arrived = script.slice(0, handled.length).map((m) => ({ method: m.method, id: m.id }));
    const order = handled.map((h) => ({ method: h.method, id: h.id }));
    const modules = [...new Set(handled.map((h) => h.module))];
    expect(instances.length <= 1, "one-module-instance").toEqual(true);
    expect(order, "handled-in-arrival-order").toEqual(arrived);
    expect(modules.length <= 1, "handled-by-one-module").toEqual(true);
    if (pending.length === 0) {
      expect(handled.length, "every-message-handled").toEqual(sent);
      expect(posted.filter((m) => m.type === "ready").length, "ready-once").toEqual(1);
    }
    expect(
      posted.filter((m) => m.type === "ready" && m.warmUpSteps > 0),
      "ready-before-the-warm-up",
    ).toEqual([]);
    // ServerNotInitialized: a request reached a module that never got `initialize`.
    expect(
      posted.filter((m) => m.error?.code === -32002),
      "no-server-not-initialized",
    ).toEqual([]);
  },
});

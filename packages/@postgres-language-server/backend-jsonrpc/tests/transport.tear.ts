/**
 * A model test of the Transport against a fake daemon socket: requests, responses in any order,
 * notifications both ways, and the socket closing or failing, two at a time.
 *
 * Run it with `bun run test`, or `bunx tear test tests/transport.tear.ts --runs 200`.
 */

import { choice, expect, host, knownBug, test, type Choice } from "@anomaly/tear/mbt";

import { Transport } from "../src/transport";

type Act =
  | { op: "request" }
  | { op: "respond"; id: number; isError: boolean; cut: number }
  | { op: "notify" }
  | { op: "serverNotify" }
  | { op: "close" }
  | { op: "error" };

interface Call {
  id: number;
  responded: boolean;
  isError: boolean;
  settled: number;
  outcome?: { isError: boolean; value: unknown };
}

interface Snap {
  calls: Call[];
  closed: boolean;
}

function frame(message: unknown): Buffer {
  const body = Buffer.from(JSON.stringify(message));
  return Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n\r\n`), body]);
}

function parseFrame(data: Buffer): { id?: number; method: string } {
  const text = data.toString("utf-8");
  return JSON.parse(text.substring(text.indexOf("\r\n\r\n") + 4));
}

// A result with multi-byte characters, unique to the request.
function resultOf(id: number) {
  return { id, text: `résultat 😀 ${id}` };
}

/**
 * The daemon's end of the socket. Like a `net.Socket`, it emits `close` after `error`, and drops
 * writes once it is closed.
 */
class FakeSocket {
  private listeners = new Map<string, ((arg?: unknown) => void)[]>();
  readonly written: Buffer[] = [];
  closed = false;

  on(event: string, fn: (arg?: unknown) => void) {
    this.listeners.set(event, [...(this.listeners.get(event) ?? []), fn]);
  }

  write(data: Buffer) {
    if (!this.closed) this.written.push(data);
  }

  destroy() {
    this.close();
  }

  emit(event: string, arg?: unknown) {
    for (const fn of this.listeners.get(event) ?? []) fn(arg);
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    this.emit("close", false);
  }
}

class App {
  readonly socket = new FakeSocket();
  readonly transport = new Transport(this.socket);
  readonly calls: Call[] = [];

  request() {
    const written = this.socket.written.length;
    const promise = this.transport.request("method", {});
    // The id is only on the wire; a closed socket drops the request.
    const id =
      this.socket.written.length > written
        ? parseFrame(this.socket.written[written]).id!
        : -1 - this.calls.length;
    const call: Call = { id, responded: false, isError: false, settled: 0 };
    this.calls.push(call);
    promise.then(
      (value) => {
        call.settled += 1;
        call.outcome = { isError: false, value };
      },
      (value) => {
        call.settled += 1;
        call.outcome = { isError: true, value };
      },
    );
    return { id };
  }

  respond(id: number, isError: boolean, cut: number) {
    const call = this.calls.find((c) => c.id === id);
    // A round may draw a second response to one request, or one after the socket closed.
    if (!call || call.responded || this.socket.closed) return { skipped: true };
    call.responded = true;
    call.isError = isError;
    const data = frame(
      isError
        ? { jsonrpc: "2.0", id, error: resultOf(id) }
        : { jsonrpc: "2.0", id, result: resultOf(id) },
    );
    const at = cut % (data.length + 1);
    this.socket.emit("data", data.subarray(0, at));
    this.socket.emit("data", data.subarray(at));
    return { skipped: false };
  }
}

const transportHost = host<App, Act, unknown, Snap>({
  open: () => new App(),
  act(app, action) {
    switch (action.op) {
      case "request":
        return app.request();
      case "respond":
        return app.respond(action.id, action.isError, action.cut);
      case "notify": {
        const written = app.socket.written.length;
        app.transport.notify("notification", {});
        const frames = app.socket.written.slice(written).map(parseFrame);
        expect(
          frames.map((f) => ({ id: f.id, method: f.method })),
          "notification-has-no-id",
        ).toEqual(app.socket.closed ? [] : [{ id: undefined, method: "notification" }]);
        return null;
      }
      case "serverNotify":
        if (!app.socket.closed) {
          app.socket.emit("data", frame({ jsonrpc: "2.0", method: "notification", params: {} }));
        }
        return null;
      case "close":
        app.socket.close();
        return null;
      case "error":
        if (!app.socket.closed) {
          app.socket.emit("error", new Error("read ECONNRESET"));
          app.socket.close();
        }
        return null;
    }
  },
  observe: (app) => ({
    calls: app.calls.map((c) => ({ ...c })),
    closed: app.socket.closed,
  }),
});

export default test<Act, undefined, { transport: typeof transportHost }>({
  id: "transport",
  maxSteps: 12,
  concurrency: 2,
  hosts: { transport: transportHost },
  choices(w): Choice<Act>[] {
    const { calls, closed } = w.snapshots.transport;
    const choices: Choice<Act>[] = [
      choice<Act>({ op: "request" }, 3),
      choice<Act>({ op: "notify" }),
      choice<Act>({ op: "serverNotify" }),
      choice<Act>({ op: "close" }),
      choice<Act>({ op: "error" }),
    ];
    if (!closed) {
      for (const call of calls) {
        if (call.responded || call.id < 0) continue;
        for (const cut of [0, 7, 21, 60]) {
          choices.push(choice<Act>({ op: "respond", id: call.id, isError: false, cut }));
        }
        choices.push(choice<Act>({ op: "respond", id: call.id, isError: true, cut: 3 }));
      }
    }
    return choices;
  },
  act(w, action) {
    w.hosts.transport.send(action);
  },
  check(w) {
    const { calls, closed } = w.snapshots.transport;
    for (const call of calls) {
      expect(call.settled <= 1, "settles-at-most-once").toEqual(true);
      if (call.responded) {
        expect(
          { id: call.id, settled: call.settled, outcome: call.outcome },
          "settles-with-its-own-response",
        ).toEqual({
          id: call.id,
          settled: 1,
          outcome: { isError: call.isError, value: resultOf(call.id) },
        });
      } else if (!closed) {
        expect({ id: call.id, settled: call.settled }, "pending-until-answered").toEqual({
          id: call.id,
          settled: 0,
        });
      }
    }
    if (closed) {
      const pending = calls.filter((c) => c.settled === 0).map((c) => c.id);
      if (pending.length > 0) knownBug("pending-requests-hang-after-close", { issue: "#1724" });
      expect(pending, "settled-after-close").toEqual([]);
    }
  },
});

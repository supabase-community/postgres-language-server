/**
 * A model test of `loadWasm` with callers that overlap the module's instantiation.
 *
 * Run it with `bun run test:tear`, after the WASM build.
 */

import { choice, expect, host, knownBug, test, type Choice } from "@anomaly/tear/mbt";

import type * as Common from "../src/common";
import type { PGLSModule } from "../src/types";
import { ModuleBoundary, importFresh, settle } from "./module-boundary";

type Act = { op: "call" } | { op: "load"; instance: number };

interface Snap {
  instances: { loaded: boolean; inits: number }[];
  pending: number[];
  /** The module each caller got, as its index among the distinct modules returned. */
  callers: (number | null)[];
}

class App {
  readonly boundary = new ModuleBoundary();
  private common!: typeof Common;
  private modules: PGLSModule[] = [];
  readonly callers: (number | null)[] = [];

  async open() {
    this.common = await importFresh<typeof Common>("common.ts", this.boundary);
    return this;
  }

  call() {
    const caller = this.callers.length;
    this.callers.push(null);
    void this.common.loadWasm().then((module) => {
      if (!this.modules.includes(module)) this.modules.push(module);
      this.callers[caller] = this.modules.indexOf(module);
    });
    return { caller };
  }
}

const loaderHost = host<App, Act, unknown, Snap>({
  open: () => new App().open(),
  act(app, action) {
    if (action.op === "call") return app.call();
    app.boundary.load(action.instance);
    return null;
  },
  settle: () => settle(),
  observe: (app) => ({
    instances: app.boundary.instances.map((i) => ({ ...i })),
    pending: app.boundary.pending(),
    callers: [...app.callers],
  }),
});

export default test<Act, undefined, { loader: typeof loaderHost }>({
  id: "load-wasm",
  maxSteps: 8,
  concurrency: 2,
  hosts: { loader: loaderHost },
  choices(w): Choice<Act>[] {
    const { pending } = w.snapshots.loader;
    return [
      choice<Act>({ op: "call" }, 2),
      ...pending.map((instance) => choice<Act>({ op: "load", instance }, 2)),
    ];
  },
  act(w, action) {
    w.hosts.loader.send(action);
  },
  check(w) {
    const { instances, pending, callers } = w.snapshots.loader;
    if (instances.length > 1) knownBug("load-wasm-instantiates-per-caller", { issue: "#1725" });
    expect(instances.length <= 1, "one-module-instance").toEqual(true);
    expect(
      instances.map((i) => i.inits),
      "initialized-once",
    ).toEqual(instances.map((i) => (i.loaded ? 1 : 0)));
    if (pending.length === 0) {
      expect(callers, "every-caller-gets-the-module").toEqual(callers.map(() => 0));
    }
  },
});

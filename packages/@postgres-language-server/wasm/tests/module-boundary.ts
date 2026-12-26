/**
 * The boundary between the package and the Emscripten module, for the model tests.
 *
 * `src/common.ts` imports the factory from `./pgls.js`. This plugin hands it a factory
 * that creates the real module, but only when the test lets the instantiation finish (`load`), so
 * a test decides which pending instantiation ends first. Every module instance it creates logs
 * the LSP messages it handles.
 *
 * Needs the WASM build (`bun run build`).
 */

import { readFileSync } from "node:fs";

import { plugin } from "bun";

import type { PGLSModule } from "../src/types";

const srcUrl = new URL("../src/", import.meta.url);
const srcDir = srcUrl.pathname;

const createPGLS = (await import(new URL("pgls.js", srcUrl).pathname)).default as (
  options: object,
) => Promise<PGLSModule>;
// Compiled once; each instance gets its own memory.
const compiled = new WebAssembly.Module(readFileSync(new URL("pgls.wasm", srcUrl)));

export interface Handled {
  module: number;
  method?: string;
  id?: number;
}

export class ModuleBoundary {
  /** Every instantiation the package started, and whether the test let it finish. */
  readonly instances: { loaded: boolean; inits: number }[] = [];
  /** Every LSP message a module handled, in order. */
  readonly handled: Handled[] = [];
  /** How many steps of the warm-up ran. */
  warmUpSteps = 0;
  private releases = new Map<number, () => void>();

  create(options: object): Promise<PGLSModule> {
    const n = this.instances.length;
    this.instances.push({ loaded: false, inits: 0 });
    return new Promise<void>((resolve) => this.releases.set(n, resolve)).then(async () => {
      const module = await createPGLS({
        ...options,
        // Synchronous, so that instantiations end in the order the test loads them.
        instantiateWasm(
          imports: WebAssembly.Imports,
          receive: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
        ) {
          receive(new WebAssembly.Instance(compiled, imports), compiled);
          return {};
        },
      });
      this.instances[n].loaded = true;
      return this.instrument(module, n);
    });
  }

  /** Lets instantiation `n` finish. */
  load(n: number) {
    const release = this.releases.get(n);
    this.releases.delete(n);
    release?.();
  }

  pending(): number[] {
    return [...this.releases.keys()];
  }

  private instrument(module: PGLSModule, n: number): PGLSModule {
    const init = module._pgls_init.bind(module);
    module._pgls_init = () => {
      this.instances[n].inits += 1;
      return init();
    };
    // Only counted: compiling the queries in every trial would take most of the test's time.
    module._pgls_warm_up = (step: number) => {
      this.warmUpSteps += 1;
      return step < 3 ? 1 : 0;
    };
    const handle = module._pgls_lsp_handle_message.bind(module);
    module._pgls_lsp_handle_message = (ptr: number) => {
      const message = JSON.parse(module.UTF8ToString(ptr));
      this.handled.push({ module: n, method: message.method, id: message.id });
      return handle(ptr);
    };
    return module;
  }
}

let current: ModuleBoundary | null = null;

plugin({
  name: "pgls module boundary",
  setup(build) {
    build.onResolve({ filter: /\/pgls\.js$/ }, (args) =>
      args.importer.startsWith(srcDir)
        ? { path: "pgls.js", namespace: "pgls-boundary" }
        : undefined,
    );
    build.onLoad({ filter: /.*/, namespace: "pgls-boundary" }, () => ({
      loader: "object",
      exports: { default: (options: object) => current!.create(options) },
    }));
  },
});

/**
 * Imports `src/<file>` with a fresh copy of every module of `src/`, so that the module-level state
 * of `common.ts` and `worker.ts` starts empty, with `boundary` behind the factory.
 */
export async function importFresh<T>(file: string, boundary: ModuleBoundary): Promise<T> {
  for (const key of Object.keys(require.cache)) {
    if (key.startsWith(srcDir)) delete require.cache[key];
  }
  current = boundary;
  return (await import(`${srcDir}${file}`)) as T;
}

/** Waits until every promise chain the last action started has run. */
export async function settle() {
  for (let i = 0; i < 3; i++) await new Promise((resolve) => setImmediate(resolve));
}

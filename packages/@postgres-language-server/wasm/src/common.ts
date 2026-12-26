/**
 * Common utilities shared between Workspace and LanguageServer APIs.
 */

import type { PGLSModule } from "./types";

// The WASM module will be loaded dynamically, once for all callers
let wasmModule: Promise<PGLSModule> | null = null;

/**
 * Detect if we're running in Node.js/Bun (vs browser)
 */
function isNode(): boolean {
  return (
    typeof process !== "undefined" &&
    process.versions != null &&
    (process.versions.node != null || process.versions.bun != null)
  );
}

/**
 * Load the WASM module.
 * This is called automatically by createWorkspace/createLanguageServer,
 * but can be called manually for preloading.
 */
export function loadWasm(): Promise<PGLSModule> {
  if (!wasmModule) {
    wasmModule = instantiate().catch((error) => {
      // Let the next call try again
      wasmModule = null;
      throw error;
    });
  }
  return wasmModule;
}

async function instantiate(): Promise<PGLSModule> {
  // Dynamic import of the Emscripten-generated module
  // @ts-expect-error - Generated JS file without type declarations
  const createPGLS = (await import("./pgls.js")).default as (
    options?: object,
  ) => Promise<PGLSModule>;

  // Build options for Emscripten module initialization
  const moduleOptions: Record<string, unknown> = {};

  if (isNode()) {
    // In Node.js/Bun, read the WASM file directly
    const { readFileSync } = await import("node:fs");
    moduleOptions.wasmBinary = readFileSync(new URL("./pgls.wasm", import.meta.url));
  } else {
    // In browser, use locateFile to help find the .wasm file
    moduleOptions.locateFile = (path: string) => {
      if (path.endsWith(".wasm")) {
        return new URL("./pgls.wasm", import.meta.url).href;
      }
      return path;
    };
  }

  // Initialize the Emscripten module
  const module = await createPGLS(moduleOptions);

  // Initialize the workspace
  const result = module._pgls_init();
  if (result !== 0) {
    throw new Error(`Failed to initialize PGLS: error code ${result}`);
  }

  return module;
}

/**
 * Do the work that the first completion would otherwise wait for, one step per task, so that
 * messages and input that arrive meanwhile are handled between the steps.
 */
export async function warmUp(module: PGLSModule): Promise<void> {
  let step = 0;
  do {
    // A task, not a microtask: those run before the next message.
    await new Promise((resolve) => setTimeout(resolve, 0));
  } while (module._pgls_warm_up(step++) !== 0);
}

/**
 * Allocate a string in WASM memory.
 */
export function allocateString(module: PGLSModule, str: string): number {
  const length = module.lengthBytesUTF8(str) + 1;
  const ptr = module._malloc(length);
  module.stringToUTF8(str, ptr, length);
  return ptr;
}

/**
 * Read and free a string from WASM memory.
 */
export function readAndFreeString(module: PGLSModule, ptr: number): string | null {
  if (ptr === 0) {
    return null;
  }
  const str = module.UTF8ToString(ptr);
  module._pgls_free_string(ptr);
  return str;
}

/**
 * Parse a result string that may be an error.
 */
export function parseResult<T>(str: string | null): T {
  if (str === null) {
    return null as T;
  }
  if (str.startsWith("ERROR:")) {
    throw new Error(str.substring(7).trim());
  }
  return JSON.parse(str) as T;
}

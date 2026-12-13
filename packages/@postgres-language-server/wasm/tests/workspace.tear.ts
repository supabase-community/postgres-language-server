/**
 * A model test of the Workspace API over the real module: files inserted, changed and removed,
 * the schema set and cleared, the configuration changed, and the reads (lint, format, completions,
 * hover, definition, references) at any offset.
 *
 * Every Workspace method is synchronous, so calls can't overlap: the test runs one at a time.
 * Run it with `bun run test:tear`, after the WASM build.
 */

import { readFileSync } from "node:fs";

import { assert, choice, expect, host, test, type Choice } from "@anomaly/tear/mbt";

import type { Configuration, PGLSModule } from "../src/types";
import { Workspace } from "../src/workspace";

const wasmDir = new URL("../wasm/", import.meta.url);
const createPGLS = (await import(new URL("pgls.js", wasmDir).pathname)).default as (
  options: object,
) => Promise<PGLSModule>;
// Compiled once; each instance gets its own memory.
const compiled = new WebAssembly.Module(readFileSync(new URL("pgls.wasm", wasmDir)));

async function instantiate(): Promise<PGLSModule> {
  const module = await createPGLS({
    instantiateWasm(
      imports: WebAssembly.Imports,
      receive: (instance: WebAssembly.Instance, module: WebAssembly.Module) => void,
    ) {
      receive(new WebAssembly.Instance(compiled, imports), compiled);
      return {};
    },
  });
  if (module._pgls_init() !== 0) throw new Error("_pgls_init failed");
  return module;
}

const paths = ["/a.sql", "/b.sql"];

const texts = [
  "",
  "select é from users;\nselect 1 from",
  "alter table users drop column email;",
  "select id, email from users where name = 'ü';",
  "SELECT * FROM posts p JOIN users u ON u.id = p.user_id",
  "create function f() returns int language plpgsql as $$ begin return 1; end $$;",
  "create function g(n int) returns int language plpgsql as $$ declare x int := n; begin return x; end $$;",
];

const configurations: Configuration[] = [
  {},
  { linter: { rules: { banDropColumn: "off" } } } as Configuration,
  { format: { keywordCase: "upper" } } as Configuration,
];
// Rejected: the 1.0 configuration has no rule groups. The previous configuration stays.
const invalidConfiguration = { linter: { rules: { safety: { banDropColumn: "off" } } } };

const schema = {
  schemas: [
    {
      id: 1,
      name: "public",
      owner: "postgres",
      allowed_users: [],
      allowed_creators: [],
      table_count: 1,
      view_count: 0,
      function_count: 0,
      total_size: "0 bytes",
      comment: null,
    },
  ],
  tables: [
    {
      id: 1,
      schema: "public",
      name: "users",
      rls_enabled: false,
      rls_forced: false,
      replica_identity: "Default",
      table_kind: "Ordinary",
      bytes: 0,
      size: "0 bytes",
      live_rows_estimate: 0,
      dead_rows_estimate: 0,
      comment: "User accounts table",
    },
  ],
  columns: [
    ["id", 23, "integer"],
    ["email", 25, "text"],
    ["name", 1043, "character varying"],
  ].map(([name, type_id, type_name], i) => ({
    name,
    table_name: "users",
    table_oid: 1,
    class_kind: "OrdinaryTable",
    number: i + 1,
    schema_name: "public",
    type_id,
    type_name,
    is_nullable: name === "name",
    is_primary_key: name === "id",
    is_unique: name !== "name",
    default_expr: null,
    varchar_length: null,
    comment: null,
  })),
  functions: [],
  types: [],
  version: {
    version: "16.0",
    version_num: 160000,
    major_version: 16,
    active_connections: 1,
    max_connections: 100,
  },
  policies: [],
  extensions: [],
  triggers: [],
  roles: [],
  typing_metadata: true,
};

type Read = "lint" | "format" | "complete" | "hover" | "definition" | "references";
// Where a read at an offset points: the start, the middle, the end, past the end, and inside a
// multi-byte character when the text has one.
type At = "start" | "middle" | "end" | "past" | "insideChar";

type Act =
  | { op: "insert"; path: string; text: number }
  | { op: "remove"; path: string }
  | { op: "setSchema" }
  | { op: "clearSchema" }
  | { op: "configure"; configuration: number }
  | { op: "configureInvalid" }
  | { op: "read"; read: Read; path: string; at: At };

/** What the workspace holds, as the test told it. */
interface Inputs {
  files: Record<string, string>;
  schema: boolean;
  configuration: number;
}

type Outcome = { value: unknown } | { error: string };

interface Reply {
  outcome: Outcome;
  /** The same read on a fresh workspace with the same inputs, for a read of an open file. */
  fresh?: Outcome;
  /** The read's text and offset, for a read of an open file. */
  text?: string;
  offset?: number;
}

interface Snap {
  inputs: Inputs;
  /** Allocations the package made with `_malloc` and hasn't freed. */
  unfreedAllocations: number;
  /** Strings a `_pgls_*` function returned that the package hasn't freed. */
  unfreedResults: number;
}

const encoder = new TextEncoder();

function byteLength(text: string): number {
  return encoder.encode(text).length;
}

/** The byte offset `at` points to in `text`, or null if it has no multi-byte character. */
function offsetOf(text: string, at: At): number | null {
  const length = byteLength(text);
  switch (at) {
    case "start":
      return 0;
    case "middle":
      return byteLength(text.slice(0, Math.floor(text.length / 2)));
    case "end":
      return length;
    case "past":
      return length + 1;
    case "insideChar": {
      const i = [...text].findIndex((c) => byteLength(c) > 1);
      return i < 0 ? null : byteLength([...text].slice(0, i).join("")) + 1;
    }
  }
}

function outcomeOf(run: () => unknown): Outcome {
  try {
    return { value: run() ?? null };
  } catch (error) {
    return { error: error instanceof Error ? error.message : `not an Error: ${String(error)}` };
  }
}

function read(workspace: Workspace, kind: Read, path: string, offset: number): unknown {
  switch (kind) {
    case "lint":
      return workspace.lint(path);
    case "format":
      return workspace.format(path);
    case "complete":
      return workspace.complete(path, offset);
    case "hover":
      return workspace.hover(path, offset);
    case "definition":
      return workspace.definition(path, offset);
    case "references":
      return workspace.references(path, offset, true);
  }
}

function apply(workspace: Workspace, inputs: Inputs) {
  workspace.configure(configurations[inputs.configuration]);
  if (inputs.schema) workspace.setSchema(schema);
  for (const [path, text] of Object.entries(inputs.files).toSorted()) {
    workspace.insertFile(path, text);
  }
}

// The reads of fresh workspaces, by inputs and read. Kept across trials: they don't change.
const freshReads = new Map<string, Outcome>();

/** A read on a fresh module given the same inputs. */
async function freshRead(inputs: Inputs, kind: Read, path: string, offset: number) {
  const key = JSON.stringify([inputs, kind, path, offset]);
  let outcome = freshReads.get(key);
  if (!outcome) {
    const workspace = new Workspace(await instantiate());
    apply(workspace, inputs);
    outcome = outcomeOf(() => read(workspace, kind, path, offset));
    freshReads.set(key, outcome);
  }
  return outcome;
}

/** Counts what the package allocates in the module's memory and what it frees. */
function track(module: PGLSModule) {
  const allocations = new Set<number>();
  const results = new Set<number>();
  const malloc = module._malloc.bind(module);
  const free = module._free.bind(module);
  module._malloc = (size: number) => {
    const ptr = malloc(size);
    allocations.add(ptr);
    return ptr;
  };
  module._free = (ptr: number) => {
    allocations.delete(ptr);
    free(ptr);
  };
  const freeString = module._pgls_free_string.bind(module);
  module._pgls_free_string = (ptr: number) => {
    results.delete(ptr);
    freeString(ptr);
  };
  for (const name of [
    "_pgls_set_schema",
    "_pgls_configure",
    "_pgls_insert_file",
    "_pgls_lint",
    "_pgls_format",
    "_pgls_complete",
    "_pgls_hover",
    "_pgls_definition",
    "_pgls_references",
  ] as const) {
    const call = (module[name] as (...args: number[]) => number).bind(module);
    (module as unknown as Record<string, unknown>)[name] = (...args: number[]) => {
      const ptr = call(...args);
      if (ptr !== 0) results.add(ptr);
      return ptr;
    };
  }
  return { allocations, results };
}

class App {
  workspace!: Workspace;
  tracked!: ReturnType<typeof track>;
  readonly inputs: Inputs = { files: {}, schema: false, configuration: 0 };

  async open() {
    const module = await instantiate();
    this.tracked = track(module);
    this.workspace = new Workspace(module);
    return this;
  }

  async act(action: Act): Promise<Reply> {
    const { workspace, inputs } = this;
    switch (action.op) {
      case "insert": {
        const text = texts[action.text];
        const outcome = outcomeOf(() => workspace.insertFile(action.path, text));
        inputs.files[action.path] = text;
        return { outcome };
      }
      case "remove": {
        const outcome = outcomeOf(() => workspace.removeFile(action.path));
        delete inputs.files[action.path];
        return { outcome };
      }
      case "setSchema":
        inputs.schema = true;
        return { outcome: outcomeOf(() => workspace.setSchema(schema)) };
      case "clearSchema":
        inputs.schema = false;
        return { outcome: outcomeOf(() => workspace.clearSchema()) };
      case "configure":
        inputs.configuration = action.configuration;
        return {
          outcome: outcomeOf(() => workspace.configure(configurations[action.configuration])),
        };
      case "configureInvalid":
        return {
          outcome: outcomeOf(() => workspace.configure(invalidConfiguration as Configuration)),
        };
      case "read": {
        const text = inputs.files[action.path];
        const offset = offsetOf(text ?? "", action.at) ?? 0;
        const outcome = outcomeOf(() => read(workspace, action.read, action.path, offset));
        if (text === undefined) return { outcome };
        const fresh = await freshRead(inputs, action.read, action.path, offset);
        return { outcome, fresh, text, offset };
      }
    }
  }
}

const workspaceHost = host<App, Act, Reply, Snap>({
  open: () => new App().open(),
  act: (app, action) => app.act(action),
  observe: (app) => ({
    inputs: structuredClone(app.inputs),
    unfreedAllocations: app.tracked.allocations.size,
    unfreedResults: app.tracked.results.size,
  }),
});

/** The byte ranges a read returns: diagnostics of lint and format, definitions and references. */
function rangesOf(kind: Read, value: unknown): { start: number; end: number }[] {
  if (kind === "lint" || kind === "definition" || kind === "references") {
    return value as { start: number; end: number }[];
  }
  if (kind === "format")
    return (value as { diagnostics: { start: number; end: number }[] }).diagnostics;
  return [];
}

export default test<Act, undefined, { workspace: typeof workspaceHost }>({
  id: "wasm-workspace",
  maxSteps: 14,
  hosts: { workspace: workspaceHost },
  choices(): Choice<Act>[] {
    const out: Choice<Act>[] = [];
    for (const path of paths) {
      for (let text = 0; text < texts.length; text++) {
        out.push(choice<Act>({ op: "insert", path, text }));
      }
      out.push(choice<Act>({ op: "remove", path }, 2));
    }
    out.push(choice<Act>({ op: "setSchema" }, 2), choice<Act>({ op: "clearSchema" }));
    for (let configuration = 0; configuration < configurations.length; configuration++) {
      out.push(choice<Act>({ op: "configure", configuration }));
    }
    out.push(choice<Act>({ op: "configureInvalid" }));
    for (const path of paths) {
      for (const kind of ["lint", "format"] as const) {
        out.push(choice<Act>({ op: "read", read: kind, path, at: "start" }, 2));
      }
      for (const kind of ["complete", "hover", "definition", "references"] as const) {
        for (const at of ["start", "middle", "end", "past", "insideChar"] as const) {
          out.push(choice<Act>({ op: "read", read: kind, path, at }));
        }
      }
    }
    return out;
  },
  act(w, action) {
    w.hosts.workspace.send(action);
  },
  reply(w, sent, reply) {
    const action = sent.action as Act;
    const { outcome, fresh, text, offset } = reply as Reply;
    if (action.op === "configureInvalid") {
      assert("error" in outcome, "invalid-configuration-throws", JSON.stringify(outcome));
      return;
    }
    if (action.op !== "read") {
      expect(outcome, "valid-call-succeeds").toEqual({ value: null });
      return;
    }
    if (text === undefined) {
      assert(
        "error" in outcome && outcome.error.includes("not found"),
        "read-of-closed-file-fails-cleanly",
        JSON.stringify(outcome),
      );
      return;
    }
    const valid = action.at !== "past" && action.at !== "insideChar";
    if (valid) {
      assert("value" in outcome, "valid-read-succeeds", JSON.stringify(outcome));
    }
    expect(outcome, "same-as-fresh-workspace").toEqual(fresh);
    if ("value" in outcome) {
      const length = byteLength(text);
      for (const range of rangesOf(action.read, outcome.value)) {
        assert(
          range.start >= 0 && range.start <= range.end && range.end <= length,
          "range-inside-text",
          `${JSON.stringify(range)} in ${length} bytes, offset ${offset}`,
        );
      }
    }
  },
  check(w) {
    const { unfreedAllocations, unfreedResults } = w.snapshots.workspace;
    expect(unfreedAllocations, "allocations-freed").toEqual(0);
    expect(unfreedResults, "results-freed").toEqual(0);
  },
});

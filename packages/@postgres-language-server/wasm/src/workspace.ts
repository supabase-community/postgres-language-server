/**
 * Workspace API - Direct access to parse, lint, format, complete, hover, definition, references.
 *
 * Use this for:
 * - Custom editor integrations
 * - Build-time SQL linting
 * - Simple tooling that doesn't need full LSP
 *
 * @example
 * ```typescript
 * import { createWorkspace } from '@postgres-language-server/wasm/workspace';
 *
 * const workspace = await createWorkspace();
 * workspace.insertFile('/query.sql', 'SELECT * FROM users;');
 * const diagnostics = workspace.lint('/query.sql');
 * const { formatted } = workspace.format('/query.sql', { keywordCase: 'upper' });
 * ```
 */

import { allocateString, loadWasm, parseResult, readAndFreeString, warmUp } from "./common.js";
import type {
  CompletionItem,
  Configuration,
  Diagnostic,
  FormatOptions,
  FormatResult,
  PGLSModule,
  Range,
  Snapshot,
  Statement,
  WorkspaceOptions,
} from "./types.js";

export type {
  Configuration,
  Diagnostic,
  CompletionItem,
  FormatOptions,
  FormatResult,
  Range,
  Snapshot,
  Statement,
  WorkspaceOptions,
  PGLSModule,
};

/**
 * The Workspace class provides a direct API for SQL parsing, linting,
 * formatting, completions, hover information, definitions, and references.
 */
export class Workspace {
  private module: PGLSModule;

  constructor(module: PGLSModule) {
    this.module = module;
  }

  /**
   * Do the work that the first completion would otherwise wait for, about 200 ms. Optional, and
   * not useful if you only format, lint or parse. Call it once the page is idle, or in a worker once
   * it is ready: it works in steps of up to 40 ms and lets the event loop run between them.
   */
  warmUp(): Promise<void> {
    return warmUp(this.module);
  }

  /**
   * Set the database schema from a Snapshot object or JSON string.
   */
  setSchema(schema: Snapshot | string): void {
    const json = typeof schema === "string" ? schema : JSON.stringify(schema);
    const jsonPtr = allocateString(this.module, json);
    try {
      const resultPtr = this.module._pgls_set_schema(jsonPtr);
      const result = readAndFreeString(this.module, resultPtr);
      if (result !== null) {
        throw new Error(result);
      }
    } finally {
      this.module._free(jsonPtr);
    }
  }

  /**
   * Clear the current schema.
   */
  clearSchema(): void {
    this.module._pgls_clear_schema();
  }

  /**
   * Set the configuration, in the shape of `postgres-language-server.jsonc`, as an object
   * or as the text of a configuration file (comments are allowed).
   *
   * It replaces the previous configuration; `{}` goes back to the defaults. Throws if the
   * configuration is invalid, and keeps the previous one then.
   */
  configure(configuration: Configuration | string): void {
    const json = typeof configuration === "string" ? configuration : JSON.stringify(configuration);
    const jsonPtr = allocateString(this.module, json);
    try {
      const resultPtr = this.module._pgls_configure(jsonPtr);
      const result = readAndFreeString(this.module, resultPtr);
      if (result !== null) {
        throw new Error(result);
      }
    } finally {
      this.module._free(jsonPtr);
    }
  }

  /**
   * Insert or update a file in the workspace.
   */
  insertFile(path: string, content: string): void {
    const pathPtr = allocateString(this.module, path);
    const contentPtr = allocateString(this.module, content);
    try {
      const resultPtr = this.module._pgls_insert_file(pathPtr, contentPtr);
      const result = readAndFreeString(this.module, resultPtr);
      if (result !== null) {
        throw new Error(result);
      }
    } finally {
      this.module._free(pathPtr);
      this.module._free(contentPtr);
    }
  }

  /**
   * Remove a file from the workspace.
   */
  removeFile(path: string): void {
    const pathPtr = allocateString(this.module, path);
    try {
      this.module._pgls_remove_file(pathPtr);
    } finally {
      this.module._free(pathPtr);
    }
  }

  /**
   * Lint a file and return diagnostics.
   */
  lint(path: string): Diagnostic[] {
    const pathPtr = allocateString(this.module, path);
    try {
      const resultPtr = this.module._pgls_lint(pathPtr);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<Diagnostic[]>(result) ?? [];
    } finally {
      this.module._free(pathPtr);
    }
  }

  /**
   * Format a file in the workspace.
   *
   * The options go on top of the `format` section of the configuration.
   * Statements that cannot be formatted (e.g. syntax errors) are kept verbatim
   * and reported in `diagnostics`. Throws if the file does not exist or the
   * options are invalid.
   */
  format(path: string, options?: FormatOptions): FormatResult {
    const pathPtr = allocateString(this.module, path);
    const optionsPtr = allocateString(this.module, JSON.stringify(options ?? {}));
    try {
      const resultPtr = this.module._pgls_format(pathPtr, optionsPtr);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<FormatResult>(result);
    } finally {
      this.module._free(pathPtr);
      this.module._free(optionsPtr);
    }
  }

  /**
   * Format a SQL string without adding it to the workspace.
   *
   * See {@link Workspace.format} for details.
   */
  formatSql(sql: string, options?: FormatOptions): FormatResult {
    const sqlPtr = allocateString(this.module, sql);
    const optionsPtr = allocateString(this.module, JSON.stringify(options ?? {}));
    try {
      const resultPtr = this.module._pgls_format_sql(sqlPtr, optionsPtr);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<FormatResult>(result);
    } finally {
      this.module._free(sqlPtr);
      this.module._free(optionsPtr);
    }
  }

  /**
   * Get completions at a position in a file.
   */
  complete(path: string, offset: number): CompletionItem[] {
    const pathPtr = allocateString(this.module, path);
    try {
      const resultPtr = this.module._pgls_complete(pathPtr, offset);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<CompletionItem[]>(result) ?? [];
    } finally {
      this.module._free(pathPtr);
    }
  }

  /**
   * Get hover information at a position in a file.
   */
  hover(path: string, offset: number): string | null {
    const pathPtr = allocateString(this.module, path);
    try {
      const resultPtr = this.module._pgls_hover(pathPtr, offset);
      const result = readAndFreeString(this.module, resultPtr);
      if (result === null) {
        return null;
      }
      if (result.startsWith("ERROR:")) {
        throw new Error(result.substring(7).trim());
      }
      return result;
    } finally {
      this.module._free(pathPtr);
    }
  }

  /**
   * Get where the name at a position in a file is declared.
   *
   * Only variables, parameters and labels of PL/pgSQL functions have one; anything else
   * returns an empty array. Like hover, it needs a schema.
   */
  definition(path: string, offset: number): Range[] {
    const pathPtr = allocateString(this.module, path);
    try {
      const resultPtr = this.module._pgls_definition(pathPtr, offset);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<Range[]>(result) ?? [];
    } finally {
      this.module._free(pathPtr);
    }
  }

  /**
   * Get the uses of the name at a position in a file, in order, with its declaration first
   * if `includeDeclaration` is set.
   *
   * See {@link Workspace.definition} for which names have them.
   */
  references(path: string, offset: number, includeDeclaration: boolean): Range[] {
    const pathPtr = allocateString(this.module, path);
    try {
      const resultPtr = this.module._pgls_references(pathPtr, offset, includeDeclaration ? 1 : 0);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<Range[]>(result) ?? [];
    } finally {
      this.module._free(pathPtr);
    }
  }

  /**
   * Parse SQL and return any parse errors.
   */
  parse(sql: string): string[] {
    const sqlPtr = allocateString(this.module, sql);
    try {
      const resultPtr = this.module._pgls_parse(sqlPtr);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<string[]>(result) ?? [];
    } finally {
      this.module._free(sqlPtr);
    }
  }

  /**
   * Split SQL into individual statements.
   *
   * Each returned `Statement` contains the SQL text and its byte offsets
   * in the original string.
   */
  splitStatements(sql: string): Statement[] {
    const sqlPtr = allocateString(this.module, sql);
    try {
      const resultPtr = this.module._pgls_split_statements(sqlPtr);
      const result = readAndFreeString(this.module, resultPtr);
      return parseResult<Statement[]>(result) ?? [];
    } finally {
      this.module._free(sqlPtr);
    }
  }

  /**
   * Get the version of the library.
   */
  version(): string {
    const resultPtr = this.module._pgls_version();
    return readAndFreeString(this.module, resultPtr) ?? "unknown";
  }
}

/**
 * Create a new Workspace instance.
 */
export async function createWorkspace(options?: WorkspaceOptions): Promise<Workspace> {
  const module = await loadWasm();
  const workspace = new Workspace(module);

  if (options?.configuration) {
    workspace.configure(options.configuration);
  }
  if (options?.schema) {
    workspace.setSchema(options.schema);
  }

  return workspace;
}

/**
 * Format a SQL string.
 *
 * Convenience wrapper that loads the WASM module on first use and returns only
 * the formatted SQL. Statements that cannot be formatted are kept verbatim; use
 * `Workspace.formatSql` to also get diagnostics for them.
 *
 * @example
 * ```typescript
 * import { format } from '@postgres-language-server/wasm';
 *
 * const sql = await format('select * from users', { keywordCase: 'upper' });
 * ```
 */
export async function format(sql: string, options?: FormatOptions): Promise<string> {
  const workspace = await createWorkspace();
  return workspace.formatSql(sql, options).formatted;
}

export default createWorkspace;

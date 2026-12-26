import { describe, expect, it, setDefaultTimeout } from "bun:test";
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// Starting Node and the binary took more than Bun's default of 5 seconds on a busy runner.
setDefaultTimeout(30_000);

const __dirname = dirname(fileURLToPath(import.meta.url));
const binPath = join(__dirname, "../bin/postgres-language-server");
const testSqlPath = join(__dirname, "test.sql");

describe("postgres-language-server bin", () => {
  it("should check a SQL file successfully", async () => {
    const result = await new Promise((resolve) => {
      const proc = spawn("node", [binPath, "check", "--disable-db", testSqlPath], {
        env: { ...process.env },
      });

      let stdout = "";
      let stderr = "";

      proc.stdout.on("data", (data) => {
        stdout += data.toString();
      });

      proc.stderr.on("data", (data) => {
        stderr += data.toString();
      });

      proc.on("close", (code) => {
        resolve({ code, stdout, stderr });
      });
    });

    expect(result.code).toBe(0);
    expect(result.stderr).toBe("");
  });

  it("should fail when file doesn't exist", async () => {
    const result = await new Promise((resolve) => {
      const proc = spawn("node", [binPath, "check", "nonexistent.sql"], {
        env: { ...process.env },
      });

      let stdout = "";
      let stderr = "";

      proc.stdout.on("data", (data) => {
        stdout += data.toString();
      });

      proc.stderr.on("data", (data) => {
        stderr += data.toString();
      });

      proc.on("close", (code) => {
        resolve({ code, stdout, stderr });
      });
    });

    expect(result.code).not.toBe(0);
  });

  // Windows has no shell scripts and no signals.
  it.skipIf(process.platform === "win32").each([
    ["kill -ABRT $$", 134],
    ["kill -KILL $$", 137],
    ["exit 3", 3],
    ["exit 0", 0],
  ])("should exit like the binary after `%s`", (script, code) => {
    const binary = join(mkdtempSync(join(tmpdir(), "pgls-bin-")), "binary");
    writeFileSync(binary, `#!/bin/sh\n${script}\n`, { mode: 0o755 });

    const result = spawnSync("node", [binPath, "check"], {
      env: { ...process.env, PGLS_BINARY: binary },
    });

    expect(result.status).toBe(code);
  });
});

// The shim reads `ldd --version` to tell musl from glibc. These run a copy of it outside the
// workspace, so no platform package resolves, on a stubbed Linux with a fake `ldd` first on the
// PATH, and check which platform package it then asks for.
describe.skipIf(process.platform === "win32")("postgres-language-server bin platform", () => {
  const resolvePackage = (lddScript, arch = "x64") => {
    const dir = mkdtempSync(join(tmpdir(), "pgls-bin-"));
    writeFileSync(join(dir, "ldd"), `#!/bin/sh\n${lddScript}\n`, { mode: 0o755 });
    const preload = join(dir, `linux-${arch}.cjs`);
    writeFileSync(
      preload,
      'Object.defineProperty(process, "platform", { value: "linux" });\n' +
        `Object.defineProperty(process, "arch", { value: "${arch}" });\n`,
    );
    const shim = join(dir, "postgres-language-server");
    copyFileSync(binPath, shim);
    const { PGLS_BINARY: _binary, ...env } = process.env;
    const result = spawnSync("node", ["-r", preload, shim, "--version"], {
      encoding: "utf8",
      env: { ...env, PATH: `${dir}${delimiter}${env.PATH}` },
    });
    return result.stderr.match(/Cannot find module '(@postgres-language-server\/[^/']+)/)?.[1];
  };

  it("picks the musl package when ldd is musl's", () => {
    // musl's ldd prints its version to stderr and exits 1
    expect(resolvePackage("echo 'musl libc (x86_64)' >&2; exit 1")).toBe(
      "@postgres-language-server/cli-x86_64-linux-musl",
    );
  });

  it("picks the arm64 musl package when ldd is musl's", () => {
    expect(resolvePackage("echo 'musl libc (aarch64)' >&2; exit 1", "arm64")).toBe(
      "@postgres-language-server/cli-aarch64-linux-musl",
    );
  });

  it("picks the gnu package when ldd is glibc's", () => {
    expect(resolvePackage("echo 'ldd (Ubuntu GLIBC 2.35-0ubuntu3.8) 2.35'")).toBe(
      "@postgres-language-server/cli-x86_64-linux-gnu",
    );
  });
});

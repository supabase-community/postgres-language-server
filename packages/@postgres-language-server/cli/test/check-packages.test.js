import { afterEach, beforeEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const script = resolve(import.meta.dir, "../scripts/check-packages.mjs");

// Every package takes a run of npm, which can exceed the default of 5 seconds on a busy machine.
setDefaultTimeout(60_000);

describe("check-packages", () => {
  let root;

  beforeEach(() => {
    root = mkdtempSync(join(tmpdir(), "check-packages-"));
  });

  afterEach(() => {
    rmSync(root, { recursive: true, force: true });
  });

  function writePackage(name, manifest, files) {
    const directory = join(root, name);
    const contents = { "package.json": JSON.stringify({ name, version: "1.0.0", ...manifest }) };
    for (const file of files) contents[file] = "content";
    for (const [file, content] of Object.entries(contents)) {
      mkdirSync(dirname(join(directory, file)), { recursive: true });
      writeFileSync(join(directory, file), content);
    }
    return directory;
  }

  function check(...directories) {
    const { status, stderr } = spawnSync("node", [script, ...directories], { encoding: "utf-8" });
    const problems = stderr.split("\n").filter((line) => line.includes("isn't packed"));
    return { status, stderr, problems: problems.toSorted() };
  }

  it("accepts packages that ship their entry points", () => {
    const library = writePackage(
      "library",
      {
        files: ["dist/"],
        main: "dist/index.js",
        types: "./dist/index.d.ts",
        exports: {
          ".": { types: "./dist/index.d.ts", import: "./dist/index.js" },
          "./rules/*": "./dist/rules/*.js",
          "./internal": null,
        },
      },
      ["dist/index.js", "dist/index.d.ts", "dist/rules/a.js"],
    );
    const cli = writePackage("cli", { bin: { tool: "bin/tool" } }, ["bin/tool"]);
    const platform = writePackage("platform", {}, ["postgres-language-server.exe"]);

    expect(check(library, cli, platform)).toMatchObject({ status: 0, problems: [] });
  });

  it("reports the missing entry points of every package", () => {
    const unbuilt = writePackage("unbuilt", { files: ["dist/"], main: "dist/index.js" }, []);
    // It's built, but `files` leaves the output out.
    const unlisted = writePackage(
      "unlisted",
      {
        files: ["lib/"],
        types: "dist/index.d.ts",
        exports: { "./a": { import: "./dist/a.js" }, "./b/*": "./dist/b/*.js" },
      },
      ["dist/index.d.ts", "dist/a.js", "dist/b/c.js"],
    );
    const cli = writePackage("cli", { bin: "bin/tool" }, []);

    expect(check(unbuilt, unlisted, cli)).toMatchObject({
      status: 1,
      problems: [
        "cli: bin points to bin/tool, which isn't packed",
        "unbuilt: main points to dist/index.js, which isn't packed",
        'unlisted: exports["./a"]["import"] points to dist/a.js, which isn\'t packed',
        'unlisted: exports["./b/*"] points to dist/b/*.js, which isn\'t packed',
        "unlisted: types points to dist/index.d.ts, which isn't packed",
      ],
    });
  });

  it("reports a file that `files` lists but that a release doesn't have", () => {
    const manifest = { files: ["bin/tool", "schema.json"], bin: "bin/tool" };
    const complete = writePackage("complete", manifest, ["bin/tool", "schema.json"]);
    const incomplete = writePackage("incomplete", manifest, ["bin/tool"]);

    expect(check(complete, incomplete)).toMatchObject({ status: 0, problems: [] });
    expect(check("--released", complete, incomplete)).toMatchObject({
      status: 1,
      problems: ["incomplete: files points to schema.json, which isn't packed"],
    });
  });

  it("reports a platform package without a binary", () => {
    const { status, stderr } = check(writePackage("platform", {}, ["schema.json"]));

    expect(status).toBe(1);
    expect(stderr).toContain("platform: has neither an entry point nor a binary");
  });
});

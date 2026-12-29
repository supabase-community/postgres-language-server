// Fails if a package wouldn't ship the files its package.json points to, e.g. because it wasn't built.
//
// Usage: node check-packages.mjs [--released] <package directory>...
//
// With --released, the files that `files` lists must exist too. generate-packages.mjs only writes some of them for a
// release, like schema.json.

import { execFile } from "node:child_process";
import * as fs from "node:fs";
import { posix, resolve } from "node:path";
import { promisify } from "node:util";

const exec = promisify(execFile);

// The platform packages have no entry points: the CLI and backend-jsonrpc resolve these files in them.
const BINARIES = ["postgres-language-server", "postgres-language-server.exe"];

const PACK_TIMEOUT_MS = 60_000;

const args = process.argv.slice(2);
const released = args.includes("--released");
const packageRoots = args.filter((arg) => arg !== "--released");

/** The paths `npm publish` would put into the tarball. */
async function packedFiles(packageRoot) {
  const { stdout } = await exec("npm", ["pack", "--dry-run", "--json", "--ignore-scripts"], {
    cwd: packageRoot,
    timeout: PACK_TIMEOUT_MS,
  });
  // An array up to npm 11, an object keyed by package name since npm 12.
  const [packed] = Object.values(JSON.parse(stdout));
  return packed.files.map(({ path }) => path);
}

/** Every file that `main`, `module`, `types`, `bin` and `exports` point to, with the field it's from. */
function entryPoints(manifest) {
  const found = [];
  const pending = ["main", "module", "types", "typings", "bin", "exports"].map((field) => [
    field,
    manifest[field],
  ]);

  while (pending.length > 0) {
    const [field, value] = pending.pop();
    if (typeof value === "string") {
      found.push({ field, path: posix.normalize(value) });
    } else if (value) {
      // `bin` by command, `exports` by subpath and condition; `null` hides a subpath
      for (const [key, nested] of Object.entries(value)) {
        pending.push([`${field}[${JSON.stringify(key)}]`, nested]);
      }
    }
  }

  return found;
}

/** The files that `files` lists. npm leaves out those that don't exist. Folders and globs are up to the entry points. */
function listedFiles(manifest) {
  return (manifest.files ?? [])
    .filter((path) => posix.extname(path) !== "" && !path.includes("*"))
    .map((path) => ({ field: "files", path: posix.normalize(path) }));
}

function isPacked(files, path) {
  const star = path.indexOf("*");
  if (star < 0) {
    return files.includes(path);
  }
  const [prefix, suffix] = [path.slice(0, star), path.slice(star + 1)];
  return files.some(
    (file) =>
      file.length > prefix.length + suffix.length &&
      file.startsWith(prefix) &&
      file.endsWith(suffix),
  );
}

async function findProblems(packageRoot) {
  const manifest = JSON.parse(fs.readFileSync(resolve(packageRoot, "package.json"), "utf-8"));
  const files = await packedFiles(packageRoot);
  const entries = entryPoints(manifest);

  if (entries.length === 0) {
    return BINARIES.some((binary) => files.includes(binary))
      ? []
      : [`${manifest.name}: has neither an entry point nor a binary`];
  }

  return [...entries, ...(released ? listedFiles(manifest) : [])]
    .filter(({ path }) => !isPacked(files, path))
    .map(({ field, path }) => `${manifest.name}: ${field} points to ${path}, which isn't packed`);
}

if (packageRoots.length === 0) {
  console.error("Usage: node check-packages.mjs [--released] <package directory>...");
  process.exit(1);
}

const problems = (await Promise.all(packageRoots.map(findProblems))).flat();
for (const problem of problems) {
  console.error(problem);
}
if (problems.length > 0) {
  process.exit(1);
}
console.log(`${packageRoots.length} packages ship their entry points`);

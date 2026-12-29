# Use with Coding Agents

A coding agent runs the CLI like any other linter: it sets the tool up in a repository, and it checks the SQL it writes before it finishes. The checks are deterministic, so the agent's job is to find the SQL and the database, and to act on the findings.

## Set up with a prompt

Paste this into your coding agent, from the root of your repository:

```
Read https://pg-language-server.com/latest/setup.txt and set up the Postgres Language Server in this repository.
```

[setup.txt](<https://pg-language-server.com/main/setup.txt>) is a plain-text file of instructions for the agent. Read it before you paste the prompt. The agent:

1. Looks for your package manager, your SQL files, your migration tool (Supabase, dbmate or goose) and your database, without changing anything.
2. Shows you a plan and waits for your OK.
3. Installs the CLI, as a development dependency in a JavaScript project, and runs `postgres-language-server init`.
4. Keeps credentials out of committed files: they go into `DATABASE_URL` or the `PG*` environment variables, or into `~/.pgpass`.
5. Runs `postgres-language-server check` on your SQL and summarizes the findings, without fixing them.
6. If you agree, adds a CI job and the lines below to `AGENTS.md`, applies fixes, or formats the SQL files.

To set it up yourself, follow [Installation](<https://pg-language-server.com/main/installation/index.md>) and the [Quick Start](<https://pg-language-server.com/main/getting_started/index.md>).

To have all the steps in the prompt itself, paste this one instead:

```
Set up the Postgres Language Server (a linter, formatter and type checker for
Postgres SQL) in this repository. Docs: https://pg-language-server.com/latest/getting_started/

First find where our SQL lives and which package manager we use, then show me
a plan and wait for my OK.

1. Add @postgres-language-server/cli as a dev dependency.
2. Run `postgres-language-server init`. Never put a real database password in
   a committed file.
3. Run `postgres-language-server check` on our SQL folders and summarize the
   findings. Don't fix anything yet.
```

## Check what the agent changes

Add these lines to `AGENTS.md`, or to the instructions file your agent reads (such as `CLAUDE.md`). The agent reads them in every session, so they work more reliably than instructions it has to look up:

```
- After changing SQL files, run `npx postgres-language-server check <changed files>` and fix what it reports in those files before finishing.
- Don't add `-- pgls-ignore` comments or disable rules to silence a finding, and don't run `check --fix --unsafe` or `format --write`, unless asked.
- A `database/connection` error means the database isn't running: tell the user. The other findings still count.
```

Replace `npx` with how your repository runs the CLI, e.g. `pnpm exec`.

The agent may still skip the check. `check` exits with a non-zero code when it finds errors, so for a gate it can't skip, run the same command in a hook after each edit, if your agent supports hooks, in a pre-commit hook with `--staged`, or in CI. Add `--error-on-warnings` to fail on warnings too. Pick the files to check:

| Files | Command |
| --- | --- |
| The files the agent edited | `postgres-language-server check <paths>` |
| The files staged for commit | `postgres-language-server check --staged` |
| The files the branch changed | `postgres-language-server check --changed --since=main` |

`--changed` compares the commits of the branch with the base branch, so it doesn't see changes that aren't committed yet. Set `vcs.defaultBranch` in `postgres-language-server.jsonc` to leave out `--since` (see [Files and VCS](<https://pg-language-server.com/main/guides/vcs_integration/#process-only-changed-files>)).

Without a database, `check` fails with a `database/connection` error when a connection is configured for a checked file. Add `--disable-db` to run only the checks that don't need one (see [Connection failures](<https://pg-language-server.com/main/guides/configure_database/#connection-failures>)). For an agent without database credentials, commit a schema file that `schema-export` wrote and set `db.schemaFile`: the type checks then run against it, with the same results on every run (see [Type checking without a database](<https://pg-language-server.com/main/features/type_checking/#without-a-database>)).

## Reporters

`--reporter` sets the format of the output:

| Reporter | Output |
| --- | --- |
| `json`, `json-pretty` | One JSON object with a `summary` and the `diagnostics`. Each diagnostic has a `severity`, a `message`, a `category` such as `lint/banDropTable`, and a `location` with the `path` and the start and end. |
| `summary` | The counts, without the diagnostics. |
| `github` | Annotations on the pull request, in GitHub Actions. |
| `gitlab` | A GitLab Code Quality report. |
| `junit` | A JUnit XML report. |

For an agent, use `json` with `--max-diagnostics=none`: every reporter shows at most 20 diagnostics by default.

```
postgres-language-server check --reporter=json --max-diagnostics=none supabase/migrations
```

See the [CLI reference](<https://pg-language-server.com/main/reference/cli/index.md>) for all options, and [Continuous Integration](<https://pg-language-server.com/main/guides/continuous_integration/index.md>) for CI jobs.

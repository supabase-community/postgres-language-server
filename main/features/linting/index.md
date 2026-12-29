# Linting

The language server provides static analysis through linting rules that detect potential issues in your SQL code. The linter analyses SQL statements for safety issues, best practices violations, and problems that could break existing applications.

## Rules

Every rule has a flat name, like `banDropColumn`, and belongs to a group: `correctness`, `safety`, `security`, `destructive`, `performance`, `style`, `typecheck`, or `nursery`. Rules can be configured individually, and groups in bulk.

See the [Rules Reference](<https://pg-language-server.com/main/reference/rules/index.md>) for the complete list of available rules and their descriptions.

## Configuration

Configure linting behavior in your `postgres-language-server.jsonc`:

```
{
  "linter": {
    // Enable/disable the linter entirely
    "enabled": true,
    "rules": {
      // Individual rule configuration: error, warn, info, off
      "banDropColumn": "error",
      "banDropTable": "warn",
      "addingRequiredField": "off"
    },
    // Configure whole groups
    "groups": {
      "style": "off"
    }
  }
}
```

The nested form from before 0.27, `"rules": { "safety": { ... } }`, is an error since 1.0. See [Upgrading to 0.27](<https://pg-language-server.com/main/guides/upgrading_to_0_27/index.md>) for the flat form of each setting.

## Suppressing Diagnostics

A `-- pgls-ignore <rule>` comment suppresses a rule for the statement below it. See [Suppressions](<https://pg-language-server.com/main/guides/suppressions/index.md>).

## Schema-Aware Analysis

Some rules require a database connection to perform schema-aware analysis, like the rules of the `typecheck` group described in [Type Checking](<https://pg-language-server.com/main/features/type_checking/index.md>). If no connection is configured, they are skipped.

## CLI Usage

`postgres-language-server check` runs the linter on files and folders. See [Checking Migrations](<https://pg-language-server.com/main/guides/checking_migrations/index.md>) and the [CLI reference](<https://pg-language-server.com/main/reference/cli/#postgres-language-server-check>).

## Autofix

Some rules can fix the issues they report. The fixes come in two kinds:

- **Safe** fixes only do what the rule asks for, e.g. add `CONCURRENTLY` to `REINDEX` (`requireConcurrentReindex`). They are left out where Postgres would reject them. `CONCURRENTLY` can't run in a transaction block or in a function body, so the safe fix only adds it where the statement surely runs outside a transaction: in a migration section without a transaction (`-- migrate:up transaction:false` for dbmate, if the statement is the only one of the section, or `-- +goose NO TRANSACTION` for goose, see [Checking migrations](<https://pg-language-server.com/main/guides/checking_migrations/index.md>)). Without section markers, we don't know whether the migration tool runs a file in a transaction. Migration tools usually do, so a file with more than one statement gets no fix, and adding `CONCURRENTLY` to a file with a single statement is an unsafe fix. It is never added on partitioned tables and system catalogs, which Postgres can't process concurrently.
- **Unsafe** fixes may change what a statement does, e.g. swap the type of a column or add `NOT VALID` to a constraint. Review them before applying them.

In the editor, the fixes are offered as quick fixes on the diagnostic, next to a quick fix that suppresses the rule for the statement with a `-- pgls-ignore <rule>` comment.

The `source.fixAll.pgls` code action applies all safe fixes of a file. To run it on save in VS Code:

```
{
  "editor.codeActionsOnSave": {
    "source.fixAll.pgls": "explicit"
  }
}
```

On the command line, `check --fix` applies the safe fixes and writes the files. Add `--unsafe` to also apply the unsafe fixes:

```
postgres-language-server check --fix migrations/
postgres-language-server check --fix --unsafe migrations/
```

Diagnostics with a fix are tagged `FIXABLE`. The summary says how many diagnostics have a fix, and with `--fix`, how many unsafe fixes it skipped. `--only` and `--skip` limit the check, and the fixes, to some rules or groups:

```
postgres-language-server check --fix --only=requireConcurrentIndexCreation migrations/
```

With `--stdin-file-path`, `check` reads the SQL from stdin and prints it to stdout, with the fixes applied if `--fix` is set. The diagnostics go to stderr:

```
cat migration.sql | postgres-language-server check --fix --unsafe --stdin-file-path=migration.sql
```

The [rules reference](<https://pg-language-server.com/main/reference/rules/index.md>) marks the rules with a fix with 🔧, and the page of each rule says whether its fix is safe. Most rules with fixes, like `requireConcurrentIndexDeletion`, `preferRobustStmts` or `preferTimestamptz`, aren't in the recommended preset (✅), so enable them first:

```
{
  "linter": {
    "rules": {
      "requireConcurrentIndexDeletion": "warn",
      "preferRobustStmts": "warn"
    }
  }
}
```

Rules marked 🛠 in the reference, like the `CONCURRENTLY` rules, only run on files in `migrations.migrationsDir` if it is set.

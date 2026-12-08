# Diagnostic Suppressions

Suppress diagnostics with comments in SQL files. Rule IDs are flat and unique (for example, `banDropTable`), while groups are metadata used to suppress related rules.

## Suppressing a Rule

Place a comment above the statement that causes the diagnostic:

```
-- pgls-ignore banDropTable
drop table users;
```

The comment applies to the whole statement, including diagnostics on its later lines and in the bodies of the functions it creates. A comment inside a statement applies to the line below it.

The accepted specifiers are:

- `lint` — all lint rules.
- `banDropTable` or `lint/banDropTable` — one rule.
- `destructive` or `lint/destructive` — all rules in a group.
- `typecheck` — typecheck diagnostics and lint rules in the `typecheck` group.
- Other non-lint diagnostic categories, such as `syntax`, continue to work as category suppressions.

A colon adds an optional explanation:

```
-- pgls-ignore banDropTable: My startup never had any users.
drop table users;
```

### Blocks and Files

Use matching start and end specifiers to suppress a block. Equivalent forms such as `banDropTable` and `lint/banDropTable` match as the same rule.

```
-- pgls-ignore-start typecheck: created in this migration
alter table users drop constraint users_pkey;
alter table users add primary key (user_id);
-- pgls-ignore-end typecheck
```

Nesting is allowed, and each start needs an end with the same normalized specifier. Use `pgls-ignore-all` at the top of a file to suppress a rule/group/category throughout that file:

```
-- pgls-ignore-all banDropTable

drop table tasks;
drop table projects;
```

Multiple comments can suppress multiple rules for a statement:

```
-- pgls-ignore banDropColumn
-- pgls-ignore typecheck
alter table tasks drop column created_at;
```

## Backward Compatibility

Comments from before 0.27, like `lint/safety/banDropColumn`, and the `pgt-ignore` prefix still work, with a deprecation warning. See [Upgrading to 0.27](<https://pg-language-server.com/main/guides/upgrading_to_0_27/#suppression-comments>).

## Notes

- Suppressing diagnostics disabled in your [configuration](<https://pg-language-server.com/main/configuration/index.md>) reports a warning because the suppression has no effect.
- Suppressions that match no diagnostic also report a warning.

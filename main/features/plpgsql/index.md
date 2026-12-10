# PL/pgSQL Support

The Postgres Language Server checks the bodies of `PL/pgSQL` functions, procedures and `DO` blocks with the rules of its [linter](<https://pg-language-server.com/main/features/linting/index.md>). Nothing has to be installed in the database: the bodies are parsed with `libpg_query`, and the rules that need names and types read them from the [database schema](<https://pg-language-server.com/main/guides/configure_database/index.md>) or from the statements of the file.

## Syntax errors

A syntax error in a body is reported on the line where PL/pgSQL rejects it, at the first token on that line that the error names. When the error names no token on its line, it covers the whole body.

## What the rules check

The rules port most checks of the [`plpgsql_check`](<https://github.com/okbob/plpgsql_check>) extension. Each rule's page names the check it ports under its sources. Among others, the rules report:

- columns, types and functions that don't exist in embedded SQL, and arguments of the wrong type
- assignments and `RETURN`s whose value doesn't fit the target or the function's result
- unused variables and parameters, and `OUT` parameters that are never set
- statements that control never reaches, and a missing `RETURN`
- `RAISE` and `GET STACKED DIAGNOSTICS` outside an exception handler, and transaction control where PL/pgSQL rejects it
- `EXECUTE` and `format()` calls whose parameters and arguments don't match

Most of these rules are in the recommended preset. Off by default are the `style` rules, like the ones about shadowed parameters and variables, the `performance` rules, `noUnsafeDynamicSql`, `volatilityMismatch`, and a few `correctness` rules, like `noQueryInExpression` and `noUnreadParameters`. Turn them on in the [configuration](<https://pg-language-server.com/main/configuration/#linter-rules>). The [rules reference](<https://pg-language-server.com/main/reference/rules/index.md>) lists every rule with its source.

The bodies of `DO` blocks are checked like function bodies. A trigger function's `NEW` and `OLD` have the columns of its trigger's table when all of its triggers in the file or the database are on one table.

## Suppressing findings

Besides [suppression comments](<https://pg-language-server.com/main/guides/suppressions/index.md>), code written for `plpgsql_check` keeps its switches: `plpgsql_check_pragma(...)` calls and `@plpgsql_check_options` comments turn off the rules that port the checks they disable. See [plpgsql\_check pragmas and options](<https://pg-language-server.com/main/guides/suppressions/#plpgsql_check-pragmas-and-options>).

## Formatting

The [formatter](<https://pg-language-server.com/main/features/formatting/index.md>) reformats PL/pgSQL bodies. Set `format.skipFnBodies` to keep them as written.

## Migrating from the plpgsql\_check integration

Earlier versions ran the `plpgsql_check` extension on each function through the database connection. That integration is removed:

- Since 1.0, a configuration with `plpgsqlCheck` fails with an error that lists the rules to turn on instead. Remove it from your configuration.
- Since 1.0, `-- pgls-ignore plpgsql_check` is an error. Suppress the rule that reports the finding instead, like `-- pgls-ignore noUnusedVariables`.
- Errors that only Postgres finds when it plans a statement, like a division by zero in a constant expression or an operator the type checker doesn't model, are no longer reported.

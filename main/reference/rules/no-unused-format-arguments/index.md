# noUnusedFormatArguments

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Since** `Unreleased`  
**Diagnostic** `lint/noUnusedFormatArguments`

**Sources**: inspired by [`plpgsql_check/format-unused-args`](<https://github.com/okbob/plpgsql_check>)

## Description

A `format()` call passes an argument that its format string never reads.

Postgres ignores arguments that no specifier reads, so a missing `%s` or a wrong position like `%1$s` instead of `%2$s` silently drops a value from the result.

The rule checks calls whose format string is a string literal, also with a `COLLATE` or concatenated from literals with `||`, in every statement and in PL/pgSQL bodies. With `VARIADIC`, the arguments are the elements of an `ARRAY[...]` of constants; other arrays are skipped. Format strings that Postgres rejects are reported by `invalidFormatString`.

## Examples

### Invalid

```
select format('update %I set name = %L', 'users', 'alice', 42);
```

```
code-block.sql:1:60 lint/noUnusedFormatArguments ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! The format string doesn't read argument 3 of format().

  > 1 │ select format('update %I set name = %L', 'users', 'alice', 42);
      │                                                            ^^
    2 │ 

  i Postgres ignores the argument.

  i Add a specifier for it, like %s or %3$s, or remove it.
```

### Valid

```
select format('update %I set name = %L where id = %s', 'users', 'alice', 42);
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnusedFormatArguments": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnusedFormatArguments
```

# invalidFormatString

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/invalidFormatString`

**Sources**: inspired by [`plpgsql_check/format-too-few-args`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/format-unterminated`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/format-bad-specifier`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/format-arg-zero`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/format-width-dollar`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/format-out-of-range`](<https://github.com/okbob/plpgsql_check>)

## Description

A `format()` call whose format string Postgres rejects.

Postgres reads the format string each time the call runs, and raises an error for a `%` that starts no valid specifier, like `%d` or a `%` at the end, for argument position `0`, for numbers that don't fit an integer, and for a specifier that reads an argument the call doesn't pass. Only `%s`, `%I` and `%L` are specifiers; `%%` is a single `%`.

The rule checks calls whose format string is a string literal, also with a `COLLATE` or concatenated from literals with `||`, in every statement and in PL/pgSQL bodies. With `VARIADIC`, the arguments are the elements of an `ARRAY[...]` of constants; for any other array, the number of arguments is unknown, so only the string itself is checked. A function named `format` in another schema of the search path may be called instead of Postgres' one, so the rule skips unqualified calls if the catalog has one, and the same holds for format strings concatenated with an `||` operator.

Port of the parser of Postgres' [`text_format`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/utils/adt/varlena.c#L5899>), as plpgsql\_check checks it.

## Examples

### Invalid

```
select format('delete from %I where id = %d', 'users', 1);
```

```
code-block.sql:1:42 lint/invalidFormatString ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Unrecognized format() specifier %d.

  > 1 │ select format('delete from %I where id = %d', 'users', 1);
      │                                          ^^
    2 │ 

  i Postgres raises an error when it runs the call.

  i The specifiers are %s, %I and %L. For a single %, write %%.
```

```
select format('%s and %s', 'a');
```

```
code-block.sql:1:23 lint/invalidFormatString ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Too few arguments for format(): specifier %s reads argument 2, but the call passes 1.

  > 1 │ select format('%s and %s', 'a');
      │                       ^^
    2 │ 

  i Postgres raises an error when it runs the call.

  i Pass an argument for each specifier.
```

### Valid

```
select format('delete from %I where id = %L', 'users', 1);
```

## How to configure

```
{
  "linter": {
    "rules": {
      "invalidFormatString": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore invalidFormatString
```

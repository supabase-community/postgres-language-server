# noUnreachableCode

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noUnreachableCode`

**Sources**: inspired by [`plpgsql_check/unreachable-code`](<https://github.com/okbob/plpgsql_check>)

## Description

Statements that control can never reach in a PL/pgSQL function or `DO` block.

Control leaves a list of statements at a `RETURN`, a `RAISE` of level `EXCEPTION`, an `EXIT` or `CONTINUE` without `WHEN`, an `IF` or `CASE` all of whose branches leave, and a `LOOP` or `WHILE true` that no `EXIT` ends. The statements after it never run, which is often a misplaced `RETURN` or a forgotten condition. Nor does the body of a `WHILE false`, or of an integer `FOR` whose constant bounds skip it, like `FOR i IN 3..1`, or raise an error, like `FOR i IN 1..NULL`, nor a branch of an `IF` or `CASE` whose condition is `false` or `NULL`, or after one whose condition is `true`.

The rule reports the first statement of each piece of unreachable code, and only code that no path reaches, whatever the values of the conditions: a `WHILE` or `FOR` loop may run zero times unless its condition is `true` or its bounds are constants that make it run, any branch may be taken unless the conditions are constants, and an exception handler may run after any statement of its block. Constants are literals and what Postgres certainly folds to one without a catalog, like `NOT false` and `1::int`, but not an operator like `1 + 1`, which can be redefined. So code disabled with `IF false THEN` is reported too: remove it, or suppress the rule there. The pragmas of plpgsql\_check, like `PERFORM plpgsql_check_pragma('disable:check')`, are not reported.

## Examples

### Invalid

```
create function sign_of(a int) returns int language plpgsql as $$
begin
  if a >= 0 then
    return 1;
  else
    return -1;
  end if;
  return 0;
end
$$;
```

```
code-block.sql:8:3 lint/noUnreachableCode ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! This code is unreachable.

     6 │     return -1;
     7 │   end if;
   > 8 │   return 0;
       │   ^^^^^^^^^
     9 │ end
    10 │ $$;

  i Control doesn't continue after this statement.

    1 │ create function sign_of(a int) returns int language plpgsql as $$
    2 │ begin
  > 3 │   if a >= 0 then
      │   ^^^^^^^^^^^^^^
    4 │     return 1;
    5 │   else

  i Remove the code, or fix the statement before it.
```

### Valid

```
create function sign_of(a int) returns int language plpgsql as $$
begin
  if a > 0 then
    return 1;
  elsif a < 0 then
    return -1;
  end if;
  return 0;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noUnreachableCode": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noUnreachableCode
```

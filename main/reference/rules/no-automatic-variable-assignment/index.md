# noAutomaticVariableAssignment

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Since** `Unreleased`  
**Diagnostic** `lint/noAutomaticVariableAssignment`

**Sources**: inspired by [`plpgsql_check/modified-auto-variable`](<https://github.com/okbob/plpgsql_check>)

## Description

Assignments to the variables that PL/pgSQL sets itself: the variable of an integer `FOR` loop, `FOUND` and the `TG_` variables.

PL/pgSQL sets the variable of an integer `FOR` loop at each iteration from a counter of its own ([`exec_stmt_fori`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L2696>)), so an assignment in the body doesn't change how often the loop runs, and is lost at the next iteration. It sets `FOUND` again after each statement that can find rows, and the `TG_` variables of a trigger function describe the event that fired it. An assignment to one of them is usually meant for a variable of its own.

Postgres accepts these assignments ([`check_assignable`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_gram.y#L3557>)), so the rule is advice. Every statement that assigns counts: `:=`, `INTO`, `GET DIAGNOSTICS`, `FETCH` and another loop over the variable. `NEW` and `OLD` aren't reported: a `BEFORE` trigger changes the row by assigning `NEW`.

## Examples

### Invalid

```
create function sum_odd(n int) returns int language plpgsql as $$
declare
  total int := 0;
begin
  for i in 1..n loop
    total := total + i;
    i := i + 1;
  end loop;
  return total;
end
$$;
```

```
code-block.sql:7:5 lint/noAutomaticVariableAssignment ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  ! PL/pgSQL sets the variable i itself.

    5 │   for i in 1..n loop
    6 │     total := total + i;
  > 7 │     i := i + 1;
      │     ^^^^^^^^^^^
    8 │   end loop;
    9 │   return total;

  i Its value comes from PL/pgSQL. Assign a variable of your own instead.
```

### Valid

```
create function sum_odd(n int) returns int language plpgsql as $$
declare
  total int := 0;
begin
  for i in 1..n by 2 loop
    total := total + i;
  end loop;
  return total;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noAutomaticVariableAssignment": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noAutomaticVariableAssignment
```

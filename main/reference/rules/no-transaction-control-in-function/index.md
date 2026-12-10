# noTransactionControlInFunction

**Group** [`correctness`](<https://pg-language-server.com/main/reference/rules/#correctness>) · **Recommended** · **Since** `Unreleased`  
**Diagnostic** `lint/noTransactionControlInFunction`

**Sources**: inspired by [`plpgsql_check/commit-in-function`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/commit-in-subtransaction`](<https://github.com/okbob/plpgsql_check>), [`plpgsql_check/sql-transaction-stmt`](<https://github.com/okbob/plpgsql_check>)

## Description

Transaction control that PL/pgSQL rejects when it runs.

Only a procedure or a `DO` block can end its transaction with `COMMIT` or `ROLLBACK`, and only outside a block with an `EXCEPTION` clause. The rule reports what fails whenever the statement runs:

- `COMMIT` or `ROLLBACK` in a function. A function always runs inside the transaction of the statement that calls it ([`_SPI_commit`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L238>)).
- `COMMIT` or `ROLLBACK` in the body of a block with an `EXCEPTION` clause, at any depth. The block runs in a subtransaction, which can't be committed or rolled back on its own ([`_SPI_commit`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L253>)). The statements of the exception handlers run after the subtransaction ended.
- A SQL statement that controls transactions, like `START TRANSACTION`, `SAVEPOINT`, `RELEASE SAVEPOINT` or `PREPARE TRANSACTION`, anywhere in PL/pgSQL ([`_SPI_execute_plan`](<https://github.com/postgres/postgres/blob/REL_18_6/src/backend/executor/spi.c#L2646>)). A block with an `EXCEPTION` clause does what a savepoint would.
- A transaction command, `COMMIT` and `ROLLBACK` too, in a constant string of `EXECUTE`, like `EXECUTE 'COMMIT'`, also in a procedure ([`exec_stmt_dynexecute`](<https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c#L4530>)).

Postgres accepts the function, so the mistake only shows when the statement runs. A procedure or `DO` block that runs inside a transaction block, or is called by a function, can't end the transaction either; that depends on the caller, and isn't reported.

## Examples

### Invalid

```
create function archive_orders() returns void language plpgsql as $$
begin
  insert into orders_archive select * from orders;
  commit;
end
$$;
```

```
code-block.sql:4:3 lint/noTransactionControlInFunction ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × COMMIT can't run in a function.

    2 │ begin
    3 │   insert into orders_archive select * from orders;
  > 4 │   commit;
      │   ^^^^^^^
    5 │ end
    6 │ $$;

  i A function runs inside the transaction of the statement that calls it, so it can't end it.

  i Make it a procedure, or let the caller end the transaction.
```

### Valid

```
create procedure archive_orders() language plpgsql as $$
begin
  insert into orders_archive select * from orders;
  commit;
end
$$;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "noTransactionControlInFunction": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore noTransactionControlInFunction
```

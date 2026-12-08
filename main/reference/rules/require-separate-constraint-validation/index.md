# requireSeparateConstraintValidation

**Group** [`safety`](<https://pg-language-server.com/main/reference/rules/#safety>) · **Recommended** · **Migrations only** · **Since** `0.25.0`  
**Diagnostic** `lint/requireSeparateConstraintValidation`

**Sources**: inspired by [`pgfence/not-valid-validate-same-tx`](<https://github.com/flvmnt/pgfence>)

## Description

Validating a constraint in the same transaction it was added as `NOT VALID` defeats the purpose.

Adding a constraint with `NOT VALID` avoids a full table scan and lock during creation. But if you immediately `VALIDATE CONSTRAINT` in the same transaction, the validation still holds the lock from the `ADD CONSTRAINT`, blocking reads and writes.

Run `VALIDATE CONSTRAINT` in a separate transaction to get the benefit of `NOT VALID`.

## Examples

### Invalid

Adding a NOT VALID constraint and validating it in the same transaction:

```
ALTER TABLE orders ADD CONSTRAINT orders_check CHECK (total > 0) NOT VALID;
ALTER TABLE orders VALIDATE CONSTRAINT orders_check;
```

```
code-block.sql:2:1 lint/requireSeparateConstraintValidation ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  × Constraint orders_check was added as NOT VALID and validated in the same transaction.

    1 │ ALTER TABLE orders ADD CONSTRAINT orders_check CHECK (total > 0) NOT VALID;
  > 2 │ ALTER TABLE orders VALIDATE CONSTRAINT orders_check;
      │ ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
    3 │ 

  i Run VALIDATE CONSTRAINT in a separate transaction to avoid holding locks during validation.
```

### Valid

```
select 1;
```

## How to configure

```
{
  "linter": {
    "rules": {
      "requireSeparateConstraintValidation": "error"
    }
  }
}
```

## How to suppress

Suppress this diagnostic with a comment:

```
-- pgls-ignore requireSeparateConstraintValidation
```

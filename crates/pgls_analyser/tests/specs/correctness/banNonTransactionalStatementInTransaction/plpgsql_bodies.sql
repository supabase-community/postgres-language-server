-- PL/pgSQL runs the statements of a body from a function, never at the top level.
do $$
begin
  -- expect_lint/banNonTransactionalStatementInTransaction
  vacuum users;
  -- expect_lint/banNonTransactionalStatementInTransaction
  execute 'create database app';
  analyze users;
end $$;

create function maintain() returns void language plpgsql as $$
begin
  -- expect_lint/banNonTransactionalStatementInTransaction
  alter system set work_mem = '4MB';
  -- expect_lint/banNonTransactionalStatementInTransaction
  execute 'vacuum users';
  -- Not a constant string.
  execute 'vacuum ' || 'users';
  -- Transaction commands are left to noTransactionControlInFunction.
  execute 'commit prepared ''tx''';
end $$;

-- Also when the procedure is called outside of a transaction block.
create procedure maintain_all() language plpgsql as $$
begin
  -- expect_lint/banNonTransactionalStatementInTransaction
  vacuum;
end $$;

call maintain_all();

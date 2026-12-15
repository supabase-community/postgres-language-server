-- Transaction commands run by EXECUTE, which PL/pgSQL rejects also in a procedure.
-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
create procedure p() language plpgsql as $$
begin
  execute 'commit';
  execute 'savepoint s';
  execute 'select 1; rollback';
end
$$;

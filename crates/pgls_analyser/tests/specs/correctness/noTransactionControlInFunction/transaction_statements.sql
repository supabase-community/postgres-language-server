-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
create procedure p() language plpgsql as $$
begin
  start transaction;
  savepoint s;
  release savepoint s;
end
$$;

do $$
begin
  abort;
end
$$;

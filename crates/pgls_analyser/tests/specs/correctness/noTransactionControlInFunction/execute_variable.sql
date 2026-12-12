-- A transaction command in a variable whose value is certainly a constant.
create procedure p() language plpgsql as $$
declare
  -- expect_lint/noTransactionControlInFunction
  sql text := 'select 1; commit';
begin
  execute sql;
end
$$;

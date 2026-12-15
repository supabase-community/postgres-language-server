-- The statements of a DO block run while it holds the locks that the statements before them
-- took. Its expressions, like the condition of an IF, are no statements.
do $$
declare
  n int8;
begin
  alter table authors add column email text;
  n := 1;
  if n > 0 then
    -- expect_lint/runningStatementWhileHoldingAccessExclusive
    update books set title = upper(title);
  end if;
end $$;

-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
create function f() returns void language plpgsql as $$
begin
  insert into t values (1);
  commit;
  if true then
    rollback and chain;
  end if;
exception when others then
  -- Reported once, as a statement of a function.
  rollback;
end
$$;

create function g() returns trigger language plpgsql as 'begin commit; return new; end';

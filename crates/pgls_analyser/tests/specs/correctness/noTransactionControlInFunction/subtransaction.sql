-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
-- expect_lint/noTransactionControlInFunction
create procedure p() language plpgsql as $$
begin
  begin
    insert into t values (1);
    commit;
  exception when others then
    null;
  end;
  begin
    for i in 1..10 loop
      begin
        rollback;
      end;
    end loop;
    begin
      null;
    exception when others then
      -- The handler of the inner block is in the body of the outer one.
      commit;
    end;
  exception when others then
    null;
  end;
end
$$;

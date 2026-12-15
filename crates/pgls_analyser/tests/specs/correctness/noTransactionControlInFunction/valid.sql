-- expect_no_diagnostics
create procedure p() language plpgsql as $$
begin
  for i in 1..10 loop
    insert into t values (i);
    commit;
  end loop;
  rollback;
  begin
    perform 1 / 0;
  exception when division_by_zero then
    -- The block's subtransaction ended before its handler runs.
    rollback;
    begin
      null;
    exception when others then
      commit;
    end;
  end;
  -- Only constant dynamic SQL is checked.
  execute 'savepoint ' || 's';
  execute 'select 1';
  set transaction isolation level serializable;
end
$$;

do $$
begin
  commit;
end
$$;

create procedure q() language plpgsql as 'begin commit; end';

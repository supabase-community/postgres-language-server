create function f(a int) returns int language plpgsql as $$
begin
  begin
    return 1 / a;
  exception
    when division_by_zero or unique_violation then
      raise notice 'caught: %', sqlerrm;
      return 0;
    when sqlstate '22003' then
      return -1;
    when others then
      raise;
  end;
exception when others then
  get stacked diagnostics a = pg_exception_detail;
  return a;
end $$;

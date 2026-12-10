-- expect_no_diagnostics
create function f() returns void language plpgsql as $$
begin
  execute 'create table items as select 1 as id';
  -- Only the result of the last statement is checked.
  execute 'select 1 as id into items; select 1';
end
$$;

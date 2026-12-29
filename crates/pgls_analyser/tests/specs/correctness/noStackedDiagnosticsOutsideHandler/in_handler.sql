-- expect_no_diagnostics
create function f() returns text language plpgsql as $$
declare
  msg text;
  ctx text;
  n bigint;
begin
  perform 1 / 0;
  -- GET DIAGNOSTICS reads the status of the last command.
  get diagnostics n = row_count;
  get current diagnostics n = row_count;
  return null;
exception when others then
  get stacked diagnostics msg = message_text;
  for i in 1..2 loop
    begin
      get stacked diagnostics ctx = pg_exception_context;
    end;
  end loop;
  return msg || ctx;
end
$$;

do $$
declare
  msg text;
begin
  perform 1 / 0;
exception when others then
  get stacked diagnostics msg = message_text;
  raise notice '%', msg;
end
$$;

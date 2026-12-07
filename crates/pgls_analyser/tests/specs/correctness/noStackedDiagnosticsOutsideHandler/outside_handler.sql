-- expect_lint/noStackedDiagnosticsOutsideHandler
-- expect_lint/noStackedDiagnosticsOutsideHandler
-- expect_lint/noStackedDiagnosticsOutsideHandler
-- expect_lint/noStackedDiagnosticsOutsideHandler
create function f() returns text language plpgsql as $$
declare
  msg text;
begin
  get stacked diagnostics msg = message_text;
  begin
    perform 1 / 0;
    get stacked diagnostics msg = pg_exception_context;
  exception when others then
    null;
  end;
  return msg;
end
$$;

do $$
declare
  msg text;
begin
  if true then
    get stacked diagnostics msg = message_text;
  end if;
end
$$;

create function g() returns text language plpgsql as 'declare m text; begin get stacked diagnostics m = message_text; return m; end';

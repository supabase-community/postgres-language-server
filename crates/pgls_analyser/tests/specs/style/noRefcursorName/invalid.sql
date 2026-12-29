-- Constant cursor names: assigned, cast, as a default, returned, in a nested block, an exception
-- handler, a DO block and a quoted body.
-- expect_lint/noRefcursorName
-- expect_lint/noRefcursorName
-- expect_lint/noRefcursorName
-- expect_lint/noRefcursorName
-- expect_lint/noRefcursorName
-- expect_lint/noRefcursorName
-- expect_lint/noRefcursorName
-- expect_lint/noRefcursorName
create function f() returns refcursor language plpgsql as $$
declare
  curs refcursor := 'first';
  bound cursor for select 1;
begin
  curs := 'mycursor';
  curs := 'other'::refcursor;
  begin
    bound := 'bound';
  exception when others then
    curs := 'failed';
  end;
  open curs for select 1;
  return 'mycursor';
end
$$;

do $$ declare c refcursor; begin c := 'c'; open c for select 1; end $$;

create function g() returns refcursor language plpgsql as 'declare c refcursor; begin c := ''c''; open c for select 1; return c; end';

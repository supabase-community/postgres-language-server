-- expect_no_diagnostics
create function app.balance(account int) returns numeric
language sql security definer set search_path = pg_catalog, app, pg_temp
as 'select sum(amount) from transfers where transfers.account = balance.account';

create procedure app.archive() language plpgsql set search_path = pg_temp as $$
begin
  insert into app.archive select * from app.transfers;
end
$$;

-- pg_catalog isn't listed, so Postgres searches it first.
create function app.f() returns int language sql set search_path = app, 'pg_temp' as 'select 1';

-- The search path of the session that creates the function, which the rule doesn't know.
create function app.g() returns int language sql set search_path from current as 'select 1';

-- Reset, then set again.
create function app.h() returns int language sql reset all set search_path = pg_temp as 'select 1';

-- A SQL-standard body is resolved when the function is created.
create function app.i(a int) returns int language sql return a + 1;
create function app.j(a int) returns int begin atomic select a + 1; end;

-- Other languages.
create function app.k() returns int language c as 'lib', 'k';
create function app.l() returns int language plpython3u as 'return 1';

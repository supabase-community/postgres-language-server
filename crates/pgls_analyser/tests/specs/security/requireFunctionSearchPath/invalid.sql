-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
create function app.balance(account int) returns numeric
language sql security definer
as 'select sum(amount) from app.transfers where transfers.account = balance.account';

create procedure app.archive() language plpgsql as $$
begin
  insert into app.archive select * from app.transfers;
end
$$;

do $$ begin perform 1; end $$;

-- Reset by a later clause.
create function app.f() returns int language sql set search_path = pg_catalog, pg_temp reset search_path as 'select 1';
create function app.g() returns int language sql set search_path = pg_catalog, pg_temp set search_path to default as 'select 1';
create function app.h() returns int language sql set search_path = pg_catalog, pg_temp reset all as 'select 1';

-- pg_catalog after another schema, and no pg_temp.
create function app.i() returns int language plpgsql set search_path = app, pg_catalog as $$
begin
  return 1;
end
$$;

-- pg_temp before pg_catalog.
create function app.j() returns int language sql set search_path = pg_temp, pg_catalog, app as 'select 1';

-- An empty search_path still searches the temporary schema first.
create function app.k() returns int language sql set search_path = '' as 'select 1';

-- Names match as written: "PG_TEMP" is another schema.
create function app.l() returns int language sql set search_path = pg_catalog, "PG_TEMP" as 'select 1';

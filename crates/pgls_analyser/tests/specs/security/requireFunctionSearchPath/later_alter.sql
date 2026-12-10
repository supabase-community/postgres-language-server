-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- Set by a later ALTER FUNCTION, which may spell the argument types differently or leave them out.
create function app.a(x int) returns int language sql as 'select x';
alter function app.a(integer) set search_path = pg_catalog, pg_temp;

create procedure app.b() language plpgsql as $$ begin end $$;
alter procedure app.b() set search_path = pg_catalog, pg_temp;

create function app.c() returns int language sql as 'select 1';
alter function app.c set search_path = pg_catalog, pg_temp;

-- Another overload.
create function app.d(x int) returns int language sql as 'select x';
alter function app.d(text) set search_path = pg_catalog, pg_temp;

-- Reset again.
create function app.e() returns int language sql as 'select 1';
alter function app.e() set search_path = pg_catalog, pg_temp;
alter function app.e() reset search_path;

create function app.f() returns int language sql set search_path = pg_catalog, pg_temp as 'select 1';
alter function app.f() reset all;

-- Replaced: the replacing function has the options of its own CREATE.
create function app.g() returns int language sql as 'select 1';
alter function app.g() set search_path = pg_catalog, pg_temp;
create or replace function app.g() returns int language sql as 'select 1';

create function app.h() returns int language sql as 'select 1';
create or replace function app.h() returns int language sql set search_path = pg_catalog, pg_temp as 'select 1';

-- Set by a later ALTER FUNCTION without pg_temp, reported at the CREATE.
create function app.i() returns int language sql as 'select 1';
alter function app.i() set search_path = '';

-- A later CREATE without OR REPLACE fails, so it replaces nothing.
create function app.j() returns int language sql as 'select 1';
create function app.j() returns int language sql set search_path = pg_catalog, pg_temp as 'select 1';

-- A CREATE OR REPLACE in a function body runs when the function is called, not with the file.
create function app.k() returns int language sql as 'select 1';
create function app.replace_k() returns void language plpgsql set search_path = pg_catalog, pg_temp as $$
begin
  create or replace function app.k() returns int language sql set search_path = pg_catalog, pg_temp as 'select 1';
end
$$;

-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- DROP SCHEMA ... CASCADE drops the functions in the schema: later statements are of a new
-- function.
create function app.a() returns int language sql as 'select 1';
drop schema app cascade;
create schema app;
create function app.a() returns int language sql as 'select 1';
alter function app.a() set search_path = pg_catalog, pg_temp;

create function b() returns int language sql as 'select 1';
drop schema if exists unrelated, public cascade;
alter function b() set search_path = pg_catalog, pg_temp;

-- Without CASCADE, Postgres rejects the drop, and the function stays.
create function app2.c() returns int language sql as 'select 1';
drop schema app2;
alter function app2.c() set search_path = pg_catalog, pg_temp;

-- Moved to another schema before the drop.
create function app3.d() returns int language sql as 'select 1';
alter function app3.d() set schema other;
drop schema app3 cascade;
alter function other.d() set search_path = pg_catalog, pg_temp;

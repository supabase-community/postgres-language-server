-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- Renamed or moved, then set under the new name.
create function app.a() returns int language sql as 'select 1';
alter function app.a() rename to a2;
alter function app.a2() rename to a3;
alter function app.a3() set search_path = pg_catalog, pg_temp;

create function app.b(x int) returns int language sql as 'select x';
alter function app.b(integer) set schema other;
alter function other.b(int) set search_path = pg_catalog, pg_temp;

create function app.c() returns int language sql as 'select 1';
alter routine app.c rename to c2;
alter routine app.c2 set schema other;
alter function other.c2() set search_path = pg_catalog, pg_temp;

-- After a rename, a CREATE OR REPLACE under the old name creates another function.
create function app.d() returns int language sql as 'select 1';
alter function app.d() rename to d2;
create or replace function app.d() returns int language sql set search_path = pg_catalog, pg_temp as 'select 1';

-- Another overload renamed.
create function app.e(x int) returns int language sql as 'select x';
create function app.e(x text) returns text language sql set search_path = pg_catalog, pg_temp as 'select x';
alter function app.e(text) rename to e2;
alter function app.e(int) set search_path = pg_catalog, pg_temp;

-- Dropped: later statements are of a new function.
create function app.f() returns int language sql as 'select 1';
drop function app.f();
create function app.f() returns int language sql as 'select 1';
alter function app.f() set search_path = pg_catalog, pg_temp;

create function app.g() returns int language sql as 'select 1';
drop routine if exists app.unrelated(), app.g;
create or replace function app.g() returns int language sql set search_path = pg_catalog, pg_temp as 'select 1';

-- Another overload dropped.
create function app.h(x int) returns int language sql as 'select x';
drop function if exists app.h(text);
alter function app.h(int) set search_path = pg_catalog, pg_temp;

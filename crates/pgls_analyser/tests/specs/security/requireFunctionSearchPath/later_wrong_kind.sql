-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- expect_lint/requireFunctionSearchPath
-- A statement for the other kind of routine doesn't find it: Postgres rejects it.
create procedure app.p() language sql as 'select 1';
alter function app.p() set search_path = pg_catalog, pg_temp;

create function app.q() returns int language sql as 'select 1';
alter procedure app.q() set search_path = pg_catalog, pg_temp;

create function app.r() returns int language sql as 'select 1';
alter procedure app.r() rename to r2;
alter function app.r() set search_path = pg_catalog, pg_temp;

create function app.s() returns int language sql as 'select 1';
drop procedure app.s();
alter function app.s() set search_path = pg_catalog, pg_temp;

-- Postgres can't change the kind of a routine with CREATE OR REPLACE.
create function app.t() returns int language sql as 'select 1';
create or replace procedure app.t() language sql set search_path = pg_catalog, pg_temp as 'select 1';

-- ROUTINE finds both kinds.
create procedure app.u() language sql as 'select 1';
alter routine app.u() set search_path = pg_catalog, pg_temp;

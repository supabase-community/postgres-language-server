-- A USING clause that casts the column to its new type does the same as no USING.
begin;
create table recipes (id int4, name varchar(20));
commit;
begin;
alter table recipes alter column name type text using name::text;
commit;
begin;
-- expect_lint/changingColumnType
alter table recipes alter column id type bigint using id::bigint;
commit;
begin;
-- expect_lint/changingColumnType
alter table recipes alter column name type text using lower(name)::text;
commit;
begin;
-- expect_lint/changingColumnType
alter table recipes alter column name type text using name::varchar(3);
commit;

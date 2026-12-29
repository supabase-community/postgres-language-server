-- DEFAULT NULL is the same as no default, except for types with a modifier and domains.
-- server_version_num: 100000
create domain code as text;
begin;
alter table core_recipe add column note text default null;
alter table core_recipe add column n int default null;
-- expect_lint/addingFieldWithDefault
alter table core_recipe add column short varchar(10) default null;
-- expect_lint/addingFieldWithDefault
alter table core_recipe add column c code default null;
commit;

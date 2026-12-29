-- expect_lint/requireTableSchema
alter table users rename constraint a to b;
-- expect_lint/requireTableSchema
alter table if exists users rename constraint a to b;
alter table public.users rename constraint a to b;
alter domain d rename constraint a to b;

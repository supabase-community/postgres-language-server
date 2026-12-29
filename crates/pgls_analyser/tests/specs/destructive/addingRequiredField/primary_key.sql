-- A primary key makes its columns NOT NULL, so adding one without a default fails on a table with
-- rows.
-- expect_lint/addingRequiredField
alter table test add column id int primary key;
-- expect_lint/addingRequiredField
alter table test add column code int, add primary key (code);
-- expect_lint/addingRequiredField
alter table test add column n int not null default null;
alter table test add column uid uuid default gen_random_uuid() primary key;
alter table test add column seq bigint generated always as identity primary key;
alter table test add column num bigserial primary key;

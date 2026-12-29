-- The objects of a schema follow its rename.
create schema billing;
create table billing.invoices (id int8);
alter schema billing rename to accounting;
select * from accounting.invoices;
create schema billing;
-- expect_lint/unknownRelation
select * from billing.invoices;

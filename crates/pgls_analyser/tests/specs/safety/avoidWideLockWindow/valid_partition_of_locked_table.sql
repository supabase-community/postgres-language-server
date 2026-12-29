-- ADD COLUMN already locked every partition.
-- expect_no_diagnostics
alter table app.parent add column note text;
alter table app.parent detach partition app.p1;

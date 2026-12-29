-- The table to attach isn't a partition yet, so ADD COLUMN didn't lock it.
alter table app.parent add column note text;
-- expect_lint/avoidWideLockWindow
alter table app.parent attach partition app.p_new for values in (1);

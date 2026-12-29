-- ALTER TABLE ONLY doesn't lock the partitions.
alter table only app.parent alter column note set default 'x';
-- expect_lint/avoidWideLockWindow
alter table app.parent detach partition app.p1;

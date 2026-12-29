-- Each DETACH locks its partition.
alter table app.parent detach partition app.p1;
-- expect_lint/avoidWideLockWindow
alter table app.parent detach partition app.p2;

-- Each error that Postgres' format() raises.
-- expect_lint/invalidFormatString
select format('Hello %s %s', 'World');
-- expect_lint/invalidFormatString
select format('Hello %x', 20);
-- expect_lint/invalidFormatString
select format('100%');
-- expect_lint/invalidFormatString
select format('%1$s %4$s', 1, 2, 3);
-- expect_lint/invalidFormatString
select format('%0$s', 'Hello');
-- expect_lint/invalidFormatString
select format('%*0$s', 'Hello');
-- expect_lint/invalidFormatString
select format('%1$', 1);
-- expect_lint/invalidFormatString
select format('%*1s', 1, 2);
-- expect_lint/invalidFormatString
select format('%2147483648$s', 1);
-- expect_lint/invalidFormatString
select format('%*s', 10);

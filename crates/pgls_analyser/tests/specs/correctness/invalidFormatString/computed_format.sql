-- Format strings written as a concatenation of literals, or with COLLATE.
-- expect_lint/invalidFormatString
select format('%' || 'd', 1);
-- expect_lint/invalidFormatString
select format('drop table %I' || ' cascade %s', 'users');
-- expect_lint/invalidFormatString
select format(('%s ' || '%s ') || '%s'::text, 1, 2);
-- expect_lint/invalidFormatString
select format('%s ' operator(pg_catalog.||) '%s', 1);
-- expect_lint/invalidFormatString
select format('%d' collate "C", 1);
-- expect_lint/invalidFormatString
select format('%s ' || '%s' collate "C", 1);

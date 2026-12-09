-- Arguments that no specifier reads.
-- expect_lint/noUnusedFormatArguments
select format('Hello', 'World');
-- expect_lint/noUnusedFormatArguments
-- expect_lint/noUnusedFormatArguments
select format('%s', 1, 2, 3);
-- expect_lint/noUnusedFormatArguments
select format('%1$s %3$s', 1, 2, 3);
-- expect_lint/noUnusedFormatArguments
select pg_catalog.format('%2$s', 1, 2);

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
-- The elements of a VARIADIC array literal are the arguments.
-- expect_lint/noUnusedFormatArguments
select format('%s', variadic array['a', 'b']);
-- A format string written as a concatenation of literals.
-- expect_lint/noUnusedFormatArguments
select format('%s ' || 'rows', 1, 2);

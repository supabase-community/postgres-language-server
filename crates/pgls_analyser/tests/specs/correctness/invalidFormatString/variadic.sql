-- The elements of a VARIADIC array literal are the arguments.
-- expect_lint/invalidFormatString
select format('%s %s', variadic array['a']);
-- expect_lint/invalidFormatString
select format('%1$s %3$s', variadic array[1, 2]);
-- expect_lint/invalidFormatString
select format('%s %s %s', variadic array[null, 'b']);

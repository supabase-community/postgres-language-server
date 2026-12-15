-- expect_no_diagnostics
select format('Hello %s %1$s %s', 'World', 'Hello again');
select format('>>%2$*1$L<<', 10, 'Hello');
select format('>>%*s<<', 10, 'Hello');
select format('%s %%', 1);
-- The number of elements of other VARIADIC arrays is unknown.
select format('%s', variadic array[['a'], ['b']]);
select format('%s', variadic tags) from t;
-- Format strings that Postgres rejects are reported by invalidFormatString.
select format('%s %d', 1, 2, 3);
select format(fmt, 1, 2) from t;

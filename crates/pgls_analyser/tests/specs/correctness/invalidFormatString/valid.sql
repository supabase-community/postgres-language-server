-- expect_no_diagnostics
select format(NULL);
select format('Hello');
select format('Hello %%%%');
select format('INSERT INTO %I VALUES(%L,%L)', 'mytab', 10, 'Hello');
select format('%1$s %3$s', 1, 2, 3);
select format('>>%-10s<<', 'Hello');
select format('>>%2$*1$L<<', 10, 'Hello');
select format('>>%*s<<', 10, 'Hello');
-- Unused arguments are fine for Postgres.
select format('%s', 1, 2);
-- With VARIADIC, the number of arguments is unknown.
select format('%s %s %s', variadic array['a']);
-- Format strings that are not literals, and other functions.
select format(fmt, 1) from t;
select format('%' || 'd', 1);
select format('%d'::varchar, 1);
select formats('%d');
select public.format('%d');

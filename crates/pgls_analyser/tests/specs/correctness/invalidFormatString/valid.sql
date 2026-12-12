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
-- The elements of a VARIADIC array literal are the arguments.
select format('%s %s', variadic array['a', 'b']);
select format('%s' || ' %s' collate "C", variadic array[1, 2]);
-- The number of elements of other VARIADIC arrays is unknown.
select format('%s %s %s %s', variadic array[['a', 'b'], ['c', 'd']]);
select format('%s %s %s', variadic array[tags]) from t;
select format('%s %s %s', variadic '{a,b,c}'::text[]);
select format('%s %s %s', variadic null::text[]);
-- Format strings that are not literals, and other functions.
select format(fmt, 1) from t;
select format('%' || fmt, 1) from t;
select format('%' || 'd' || fmt, 1) from t;
select format('%d'::varchar, 1);
select formats('%d');
select public.format('%d');

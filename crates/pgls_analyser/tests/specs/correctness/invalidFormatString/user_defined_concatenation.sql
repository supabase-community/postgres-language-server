-- A || operator of another schema on the search path may be called instead of Postgres' one.
create operator public.|| (leftarg = text, rightarg = text, function = pg_catalog.textcat);
select format('%' || 'd', 1);
-- expect_lint/invalidFormatString
select format('%d', 1);

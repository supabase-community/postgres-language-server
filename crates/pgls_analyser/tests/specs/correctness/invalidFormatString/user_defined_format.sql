-- catalog: builtin
-- A format function of another schema on the search path may be called instead of Postgres' one.
create function format(text, integer) returns text language sql as $$ select $1 $$;
select format('%d', 1);
-- expect_lint/invalidFormatString
select pg_catalog.format('%d', 1);

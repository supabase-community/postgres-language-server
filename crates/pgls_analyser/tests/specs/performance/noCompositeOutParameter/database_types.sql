-- expect_lint/noCompositeOutParameter
-- The row type of a table that only the database has, here a system catalog.
create function f(out c pg_catalog.pg_class, out n int) language plpgsql as $$
begin
end
$$;

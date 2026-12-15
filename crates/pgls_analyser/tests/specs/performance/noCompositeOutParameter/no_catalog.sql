-- catalog: none
-- expect_no_diagnostics
-- Without a database, a type the file doesn't create is unknown.
create function f(out c pg_catalog.pg_class, out n int) language plpgsql as $$
begin
end
$$;

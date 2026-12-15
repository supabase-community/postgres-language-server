-- expect_no_diagnostics
create type compostype as (x int, y varchar);
create function compos() returns compostype language plpgsql as $$
begin
  return (1, 'hello'::varchar);
end;
$$;

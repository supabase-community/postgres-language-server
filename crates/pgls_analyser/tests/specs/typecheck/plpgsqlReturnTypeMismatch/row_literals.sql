-- A literal of unknown type in a ROW stays unknown, which matches no column type.
-- expect_lint/plpgsqlReturnTypeMismatch
create type compostype as (x int, y varchar);
create function compos() returns compostype language plpgsql as $$
begin
  return (1, 'hello');
end;
$$;

-- RETURN QUERY EXECUTE returns the rows of each statement of constant dynamic SQL.
create function typecheck_ret_execute_several() returns setof int language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query execute 'select 1; select ''a''::text';
  -- expect_lint/plpgsqlReturnTypeMismatch
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query execute 'select 1, 2; select 3; select ''b''::text';
  return query execute 'select 1; select 2';
end
$$;

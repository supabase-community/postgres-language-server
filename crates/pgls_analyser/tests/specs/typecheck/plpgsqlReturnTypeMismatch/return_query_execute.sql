-- RETURN QUERY EXECUTE of a constant query whose rows don't match the declared result.
create function typecheck_ret_execute() returns setof int language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query execute 'select 1, 2';
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query execute 'select ''a''::text';
  return query execute 'select 1';
  -- Only constant dynamic SQL is checked.
  return query execute 'select ' || '''a''::text';
end
$$;

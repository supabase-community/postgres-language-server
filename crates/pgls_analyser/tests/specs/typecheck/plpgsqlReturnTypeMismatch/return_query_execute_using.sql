-- The $n of constant dynamic SQL have the types of the values of USING.
create function typecheck_ret_execute_using(t text) returns setof int language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query execute 'select $1' using t;
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query execute 'select $1' using 'a';
  return query execute 'select $1' using 1;
end
$$;

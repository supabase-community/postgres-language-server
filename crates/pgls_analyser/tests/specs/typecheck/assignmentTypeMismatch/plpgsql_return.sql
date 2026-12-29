-- Values of RETURN and RETURN NEXT whose conversion to the result type through text certainly fails.
create function typecheck_return_flag(done boolean) returns int language plpgsql as $$
begin
  if done is null then
    return null::boolean;
  end if;
  -- expect_lint/assignmentTypeMismatch
  return done;
end
$$;

create function typecheck_return_next_time() returns setof int language plpgsql as $$
begin
  return next 1;
  -- expect_lint/assignmentTypeMismatch
  return next now();
end
$$;

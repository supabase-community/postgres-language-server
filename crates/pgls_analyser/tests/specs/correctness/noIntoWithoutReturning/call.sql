-- A CALL of a procedure without output parameters returns no rows, so a cursor and RETURN QUERY
-- can't run it.
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create procedure log_event(msg text) language sql as $$ select 1 $$;
create procedure touch() language sql as $$ select 1 $$;
create procedure touch(n int) language sql as $$ select 1 $$;
create function f() returns setof int language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  open c for call log_event('a');
  for r in call log_event('a') loop
    null;
  end loop;
  for r in execute 'call touch()' loop
    null;
  end loop;
  -- No overload has output parameters.
  return query call public.touch(1);
  return query execute 'call log_event($1)' using 'a';
end
$$;

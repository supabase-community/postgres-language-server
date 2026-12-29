-- expect_lint/noUnusedExecuteParameters
-- expect_lint/noUnusedExecuteParameters
-- expect_lint/noUnusedExecuteParameters
-- expect_lint/noUnusedExecuteParameters
-- expect_lint/noUnusedExecuteParameters
create function f(a int, t text) returns setof int language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  -- No parameter read.
  execute 'select 1' using a;
  begin
    -- A value in the middle.
    for r in execute 'select $1, $3' using a, t, a loop
      null;
    end loop;
  exception when others then
    return query execute 'select 1' using a, t;
  end;
  open c for execute 'select $2' using a, t;
end
$$;

-- expect_lint/noUnusedExecuteParameters
do $$
begin
  execute 'create table x (a int)' using 1;
end
$$;

-- expect_lint/noUnusedExecuteParameters
create function g(a int) returns void language plpgsql as '
begin
  execute ''select 1'' using a;
end
';

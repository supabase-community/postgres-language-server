-- expect_lint/noUndefinedExecuteParameters
-- expect_lint/noUndefinedExecuteParameters
-- expect_lint/noUndefinedExecuteParameters
-- expect_lint/noUndefinedExecuteParameters
-- expect_lint/noUndefinedExecuteParameters
create function f(a int, t text) returns setof int language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  -- No USING clause.
  execute 'select $1';
  begin
    -- Beyond the USING values, once per number.
    for r in execute 'select $2, $3, $3' using a loop
      null;
    end loop;
  exception when others then
    return query execute E'select \'x\', $2' using a;
  end;
  open c for execute 'select $1';
end
$$;

-- expect_lint/noUndefinedExecuteParameters
do $$
begin
  execute $q$insert into t values ($1, $2)$q$ using 1;
end
$$;

-- expect_lint/noUndefinedExecuteParameters
create function g() returns void language plpgsql as '
begin
  execute ''select $1'';
end
';

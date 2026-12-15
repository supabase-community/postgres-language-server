-- expect_lint/noConstantExecute
-- expect_lint/noConstantExecute
-- expect_lint/noConstantExecute
-- expect_lint/noConstantExecute
-- expect_lint/noConstantExecute
create function f(a int) returns setof int language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  execute 'delete from queue where done';
  begin
    for r in execute 'select 1' loop
      null;
    end loop;
  exception when others then
    return query execute $q$select 2$q$;
  end;
  open c for execute 'select 3';
  -- A USING value that isn't read doesn't make it dynamic.
  execute 'select 4' using a;
end
$$;

-- expect_lint/noConstantExecute
do $$
begin
  execute 'create table x (a int)';
end
$$;

-- expect_lint/noConstantExecute
create function g() returns void language plpgsql as '
begin
  execute ''truncate t'';
end
';

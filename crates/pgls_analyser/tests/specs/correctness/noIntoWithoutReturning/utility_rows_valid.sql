-- expect_no_diagnostics
create function f() returns setof text language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  -- EXPLAIN and SHOW return rows.
  open c for execute 'explain select 1';
  for r in execute 'show search_path' loop
    null;
  end loop;
  return query execute 'show search_path';
  return query explain select 1;
  -- FETCH, EXECUTE and CALL return rows depending on what they run.
  open c for execute 'fetch next from d';
  return query execute 'execute q';
  open c for execute 'call p()';
  -- Without INTO, EXECUTE runs any statement.
  execute 'vacuum';
end
$$;

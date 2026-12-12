-- expect_no_diagnostics
create function f(query text) returns setof int language plpgsql as $$
declare
  c refcursor;
begin
  -- Without INTO, EXECUTE runs an empty string.
  execute '';
  -- A string that isn't a constant.
  return query execute query;
  open c for execute '' || query;
  return query execute 'select 1';
end
$$;

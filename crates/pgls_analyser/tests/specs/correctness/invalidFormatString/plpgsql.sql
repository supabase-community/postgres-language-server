-- Calls in PL/pgSQL bodies: expressions, statements, nested blocks, exception handlers.
create function drop_partition(name text, id int) returns void language plpgsql as $$
declare
  -- expect_lint/invalidFormatString
  label text := format('partition %d', id);
begin
  -- expect_lint/invalidFormatString
  execute format('drop table %I.%I', name);
  begin
    -- expect_lint/invalidFormatString
    raise notice '%', format('dropped %s %s', name);
  exception when others then
    -- expect_lint/invalidFormatString
    raise exception using message = format('failed: %', sqlerrm);
  end;
  perform format('%s', name);
end
$$;

-- The statements and expressions of DO blocks too.
do $$
begin
  -- expect_lint/invalidFormatString
  perform format('%1$s %2$s', 'only one');
end
$$;

-- A body in single quotes.
create function greet(name text) returns text language plpgsql as '
begin
  -- expect_lint/invalidFormatString
  return format(''hello %z'', name);
end
';

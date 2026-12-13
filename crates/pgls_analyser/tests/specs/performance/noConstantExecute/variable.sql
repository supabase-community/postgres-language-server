-- A variable whose value is certainly a constant when EXECUTE runs it.
-- expect_lint/noConstantExecute
-- expect_lint/noConstantExecute
-- expect_lint/noConstantExecute
create function f(n int) returns setof int language plpgsql as $$
declare
  d text := 'delete from queue where done';
  k constant text := 'select 1';
  sql text;
begin
  execute d;
  return query execute k;
  sql := 'select 2';
  if n > 0 then
    execute sql;
  end if;
end
$$;

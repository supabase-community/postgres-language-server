-- expect_no_diagnostics
-- Read by name, qualified with the function's name, by number, in queries, nested blocks and
-- handlers, and through USING of dynamic SQL.
create function f(a int, b int, int, d int, e text, g int) returns int language plpgsql as $$
begin
  begin
    perform * from unknown_table t where t.id = f.b;
  exception when others then
    raise notice '%', $3;
  end;
  execute 'select $1' using d;
  execute e;
  if g is null then
    return a;
  end if;
  return 0;
end
$$;

-- Assigned only: noUnreadParameters reports it.
create function g(a int) returns int language plpgsql as $$
begin
  a := 1;
  return 0;
end
$$;

-- OUT parameters: noUnassignedOutParameters reports them.
create function h(out a int) language plpgsql as $$
begin
end
$$;

-- A name that is also a column, or a name of an ALIAS FOR.
create function i(id int, int) returns int language plpgsql as $$
declare
  second alias for $2;
begin
  return (select max(id) from unknown_table) + second;
end
$$;

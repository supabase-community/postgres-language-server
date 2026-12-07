-- expect_no_diagnostics
-- Reads in SQL statements and expressions, with or without a catalog.
create function reads(a int) returns int language plpgsql as $$
declare
  in_query int := 1;
  in_insert int := 2;
  in_condition boolean := true;
  in_raise text := 'x';
  in_assert boolean := true;
  in_exit int := 3;
  in_case int := 4;
  in_cursor int := 5;
  returned int := 6;
  c cursor for select in_cursor;
  r record;
begin
  perform * from unknown_table t where t.id = in_query;
  insert into unknown_table values (in_insert);
  if in_condition then
    raise notice '%', in_raise;
  end if;
  assert in_assert;
  loop
    exit when in_exit > 0;
  end loop;
  case in_case when 1 then null; else null; end case;
  for r in c loop
    raise notice '%', r;
  end loop;
  return returned;
end
$$;

-- A name that is also a column counts as a read.
create function columns() returns int language plpgsql as $$
declare
  id int := 1;
begin
  return (select max(id) from unknown_table);
end
$$;

-- Assigned only: noUnreadVariables reports it.
create function assigned() returns void language plpgsql as $$
declare
  x int;
  y int := 1;
begin
  x := 1;
end
$$;

-- Cursors: FETCH, MOVE and CLOSE read theirs, and the expression of MOVE.
create function cursors(p refcursor) returns void language plpgsql as $$
declare
  z_offset int := 10;
  c cursor for select 1;
begin
  move absolute z_offset from p;
  open c;
  close c;
end
$$;

-- The variable of an integer FOR loop, the arguments of a cursor, SQLSTATE and SQLERRM.
create function implicit() returns void language plpgsql as $$
declare
  c cursor (k int) for select 1;
begin
  for i in 1..3 loop
    null;
  end loop;
  open c(1);
  close c;
exception when others then
  null;
end
$$;

-- A name of an ALIAS FOR may be any variable.
create function aliases(int) returns int language plpgsql as $$
declare
  a alias for $1;
  b int;
begin
  return a + 1;
end
$$;

-- A variable that carries a plpgsql_check pragma.
create function pragmas() returns void language plpgsql as $$
declare
  d int := plpgsql_check_pragma('disable:check');
begin
end
$$;

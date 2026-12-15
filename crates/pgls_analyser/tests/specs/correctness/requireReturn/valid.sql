-- expect_no_diagnostics
-- Every path returns or raises.
create function f(a int) returns int language plpgsql as $$
begin
  if a > 0 then
    return 1;
  else
    raise exception 'not positive';
  end if;
end
$$;

-- A CASE without ELSE raises when no WHEN matches.
create function f(a int) returns int language plpgsql as $$
begin
  case a
    when 1 then return 1;
    when 2 then return 2;
  end case;
end
$$;

-- LOOP only ends by an EXIT.
create function f(a int) returns int language plpgsql as $$
begin
  loop
    a := a + 1;
    if a > 10 then
      return a;
    end if;
  end loop;
end
$$;

-- The handlers return or raise.
create function f(a int) returns int language plpgsql as $$
begin
  return 10 / a;
exception
  when division_by_zero then
    return null;
  when others then
    raise;
end
$$;

-- PL/pgSQL returns at the end of these.
create function f() returns void language plpgsql as $$ begin perform 1; end $$;
create function f() returns setof int language plpgsql as $$ begin return next 1; end $$;
create function f() returns table(a int) language plpgsql as $$ begin a := 1; return next; end $$;
create function f(out a int) language plpgsql as $$ begin a := 1; end $$;
create function f(inout a int) returns int language plpgsql as $$ begin a := a + 1; end $$;
create procedure p() language plpgsql as $$ begin perform 1; end $$;
create procedure p(inout a int) language plpgsql as $$ begin a := 1; end $$;
create function f() returns event_trigger language plpgsql as $$ begin raise notice '%', tg_tag; end $$;
do $$ begin raise notice 'done'; end $$;

-- Other languages are not looked at.
create function f() returns int language sql as $$ select 1 $$;

-- WHILE true only ends by an EXIT, like LOOP.
create function f() returns int language plpgsql as $$
begin
  while true loop
    return 1;
  end loop;
end
$$;

-- An integer FOR with constant bounds runs at least once.
create function f() returns int language plpgsql as $$
begin
  for i in 1..3 loop
    return i;
  end loop;
end
$$;

create function f() returns int language plpgsql as $$
begin
  for i in reverse 3..1 loop
    return i;
  end loop;
end
$$;

-- Constants without operators: parentheses, NOT on a boolean, a minus before an integer, and
-- casts to boolean and integer.
create function f() returns int language plpgsql as $$
begin
  while (not false)::boolean loop
    return 1;
  end loop;
end
$$;

create function f() returns int language plpgsql as $$
begin
  for i in -(3)..cast(-1 as integer) loop
    return i;
  end loop;
end
$$;

-- A branch whose condition is true is always taken.
create function f() returns int language plpgsql as $$
begin
  if true then
    return 1;
  end if;
end
$$;

create function f(a int) returns int language plpgsql as $$
begin
  case
    when a > 0 then
      return a;
    when true then
      return 0;
  end case;
end
$$;

-- Casts to smallint and bigint.
create function f() returns int language plpgsql as $$
begin
  for i in 1::bigint..3::smallint loop
    return i;
  end loop;
end
$$;

-- A FOR whose bound is beyond the range of integer raises an error: control doesn't reach the
-- end.
create function f() returns int language plpgsql as $$
begin
  for i in 1..99999999999999999999 loop
    return i;
  end loop;
end
$$;

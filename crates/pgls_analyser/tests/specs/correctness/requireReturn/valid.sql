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

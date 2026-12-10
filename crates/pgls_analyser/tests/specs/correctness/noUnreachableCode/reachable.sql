-- expect_no_diagnostics
create function f(a int) returns int language plpgsql as $$
begin
  -- Without ELSE, control continues when no condition holds.
  if a > 0 then
    return 1;
  end if;
  -- WHILE and FOR loops may run zero times, unless their condition or bounds are constants.
  while a < 0 loop
    return 2;
  end loop;
  for i in 1..a loop
    return i;
  end loop;
  -- An EXIT ends the LOOP.
  loop
    exit when a > 10;
    a := a + 1;
  end loop;
  <<outer>> loop
    loop
      exit outer;
    end loop;
  end loop;
  -- A handler may run after any statement of its block, and the INSERT may raise
  -- unique_violation.
  begin
    insert into t values (a);
    raise division_by_zero;
  exception when unique_violation then
    null;
  end;
  -- RAISE below EXCEPTION only reports a message.
  raise notice 'a is %', a;
  return a;
end
$$;

-- PL/pgSQL adds a RETURN at the end of a function without a result.
create function g() returns void language plpgsql as $$
begin
  return;
end
$$;

-- Other languages are not looked at.
create function h() returns int language sql as $$ select 1 $$;

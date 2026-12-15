-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
create function f(a int) returns int language plpgsql as $$
begin
  if a = 1 then
    raise exception 'one';
    a := 2;
  end if;
  loop
    exit;
    a := 3;
  end loop;
  for i in 1..a loop
    continue;
    a := 4;
  end loop;
  -- A CASE without ELSE raises when no WHEN matches.
  case a
    when 5 then return 5;
    when 6 then return 6;
  end case;
  -- Only the first statement of the piece is reported.
  a := 7;
  a := 8;
  return a;
end
$$;

-- A procedure and a DO block.
create procedure p() language plpgsql as $$
begin
  return;
  commit;
end
$$;

do $$
begin
  loop
    perform pg_sleep(1);
  end loop;
  raise notice 'never';
end
$$;

-- A FOR with constant bounds runs at least once, and WHILE true only ends by an EXIT.
create function g() returns int language plpgsql as $$
begin
  for i in 1..3 loop
    return i;
  end loop;
  raise notice 'never';
end
$$;

do $$
begin
  while true loop
    perform pg_sleep(1);
  end loop;
  raise notice 'never';
end
$$;

-- Constants without operators: NOT on a boolean and a cast to boolean, and a cast to int.
do $$
begin
  while not false::boolean loop
    perform pg_sleep(1);
  end loop;
  raise notice 'never';
end
$$;

create function h() returns int language plpgsql as $$
begin
  for i in (1)::int..3 loop
    return i;
  end loop;
  raise notice 'never';
end
$$;

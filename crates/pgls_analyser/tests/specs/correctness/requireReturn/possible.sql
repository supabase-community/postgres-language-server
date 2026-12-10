-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- Every path ends without a RETURN.
create function f() returns int language plpgsql as $$
begin
  raise notice 'no result';
end
$$;

-- Some path ends without a RETURN: a WHILE runs zero times when its condition is false.
create function f(n int) returns int language plpgsql as $$
begin
  while n > 0 loop
    return n;
  end loop;
end
$$;

-- An EXIT leaves a WHILE true loop.
create function f(n int) returns int language plpgsql as $$
begin
  while true loop
    exit when n > 0;
    return n;
  end loop;
end
$$;

-- A FOR whose lower bound is above the upper one runs zero times, and with REVERSE one below.
create function f() returns int language plpgsql as $$
begin
  for i in 3..1 loop
    return i;
  end loop;
end
$$;

create function f() returns int language plpgsql as $$
begin
  for i in reverse 1..3 loop
    return i;
  end loop;
end
$$;

-- An exception handler may run after any statement of its block.
create function f(t text) returns regproc language plpgsql as $$
begin
  return t::regproc;
exception when undefined_function then
  raise notice 'no function %', t;
end
$$;

-- An EXIT leaves the labelled block, in a nested block too.
create function f(a int) returns int language plpgsql as $$
<<outer>>
begin
  begin
    if a > 0 then
      exit outer;
    end if;
  end;
  return a;
end outer;
$$;

-- Triggers return the row, or NULL.
create function f() returns trigger language plpgsql as $$
begin
  new.updated_at := now();
end
$$;

-- A function that returns a row type.
create function f() returns pg_class language plpgsql as 'begin perform 1; end';

-- A CASE with an ELSE that continues.
create function f(a int) returns int language plpgsql as $$
begin
  case a
    when 1 then return 1;
    else null;
  end case;
end
$$;

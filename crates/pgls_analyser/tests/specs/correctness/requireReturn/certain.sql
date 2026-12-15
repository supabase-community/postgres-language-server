-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- options: {"report": "certain"}
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- expect_lint/requireReturn
-- No path returns.
create function f() returns int language plpgsql as $$
begin
  raise notice 'no result';
end
$$;

-- Triggers return the row, or NULL.
create function f() returns trigger language plpgsql as $$
begin
  new.updated_at := now();
end
$$;

-- The handler doesn't return either.
create function f(p int) returns int language plpgsql as $$
begin
  begin
    raise exception 'error %', p;
  exception when others then
    raise notice 'caught';
  end;
end
$$;

-- The only RETURN can't be reached.
create function f() returns int language plpgsql as $$
<<b>>
begin
  exit b;
  return 1;
end b;
$$;

-- A function that returns a row type, in a quoted body.
create function f() returns pg_class language plpgsql as 'begin perform 1; end';

-- Where some path returns, nothing is reported: the trigger may only fire on INSERT and
-- UPDATE.
create function f() returns trigger language plpgsql as $$
begin
  if tg_op = 'INSERT' then
    return new;
  elsif tg_op = 'UPDATE' then
    return new;
  end if;
end
$$;

create function f(n int) returns int language plpgsql as $$
begin
  while n > 0 loop
    return n;
  end loop;
end
$$;

create function f(t text) returns regproc language plpgsql as $$
begin
  return t::regproc;
exception when undefined_function then
  raise notice 'no function %', t;
end
$$;

-- A FOR whose lower bound is above the upper one, and with REVERSE below, never runs its body,
-- nor does a WHILE whose condition is false.
create function f() returns int language plpgsql as $$
begin
  for i in 3..1 loop
    return i;
  end loop;
end
$$;

create function f() returns int language plpgsql as $$
begin
  for i in reverse -1..(1) loop
    return i;
  end loop;
end
$$;

create function f() returns int language plpgsql as $$
begin
  while not true loop
    return 1;
  end loop;
end
$$;

-- A branch whose condition is false or NULL is never taken, and a WHILE whose condition is NULL
-- never runs its body.
create function f() returns int language plpgsql as $$
begin
  if false then
    return 1;
  elsif null then
    return 2;
  end if;
end
$$;

create function f() returns int language plpgsql as $$
begin
  while null loop
    return 1;
  end loop;
end
$$;

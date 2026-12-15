-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- A branch whose condition is false or NULL is never taken, also code disabled with IF false.
create function f(a int) returns int language plpgsql as $$
begin
  if false then
    raise notice 'disabled';
  end if;
  return a;
end
$$;

-- No branch after one whose condition is true is taken.
create function f(a int) returns int language plpgsql as $$
begin
  if a > 0 then
    return 1;
  elsif not false then
    return 2;
  else
    return 3;
  end if;
  return 0;
end
$$;

-- A CASE in which no WHEN holds, and without ELSE, raises case_not_found.
do $$
begin
  case
    when null then
      raise notice 'null';
  end case;
  raise notice 'after';
end
$$;

-- A WHILE whose condition is NULL never runs its body.
do $$
begin
  while null loop
    raise notice 'never';
  end loop;
end
$$;

-- A FOR converts its bounds to integer: beyond its range, it raises an error.
do $$
begin
  for i in 1..2147483648 loop
    raise notice '%', i;
  end loop;
  raise notice 'after';
end
$$;

-- Casts to smallint and bigint keep the value.
do $$
begin
  for i in 3::bigint..1::smallint loop
    raise notice '%', i;
  end loop;
end
$$;

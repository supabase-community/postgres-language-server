-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- expect_lint/noUnreachableCode
-- A FOR whose lower bound is above the upper one, and with REVERSE below, never runs its body,
-- nor does a WHILE whose condition is false. The code after them runs.
create function f() returns int language plpgsql as $$
begin
  for i in 3..1 loop
    raise notice '%', i;
    return i;
  end loop;
  return 0;
end
$$;

do $$
begin
  for i in reverse -1..1 loop
    perform plpgsql_check_pragma('disable:check');
    raise notice '%', i;
  end loop;
end
$$;

do $$
begin
  while not true loop
    raise notice 'never';
  end loop;
end
$$;

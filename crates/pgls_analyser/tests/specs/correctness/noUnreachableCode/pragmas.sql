-- expect_lint/noUnreachableCode
create function f() returns int language plpgsql as $$
begin
  return 1;
  -- plpgsql_check's pragmas are no code.
  perform plpgsql_check_pragma('disable:check');
  perform 'PRAGMA:enable:check';
  -- The first statement after them is.
  raise notice 'never';
end
$$;

create function g() returns int language plpgsql as $$
begin
  return 1;
  perform plpgsql_check_pragma('disable:check');
end
$$;

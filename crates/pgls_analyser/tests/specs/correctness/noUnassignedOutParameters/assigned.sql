-- expect_no_diagnostics
-- Assigned by :=, INTO, GET DIAGNOSTICS, a FOR loop, and in a handler.
create function f(out a int, out b int, out c int, out d int, out e int)
language plpgsql as $$
begin
  a := 1;
  select 1, 2 into b, c;
  get diagnostics d = row_count;
  for e in select 3 loop
  end loop;
exception when others then
  a := 0;
end
$$;

-- The rows of RETURN QUERY don't come from the OUT parameters.
create function g() returns table (a int, b int) language plpgsql as $$
begin
  return query select 1, 2;
end
$$;

create function h() returns table (a int, b int) language plpgsql as $$
begin
  return query execute 'select 1, 2';
end
$$;

-- An argument of CALL may be passed to an OUT parameter, which PL/pgSQL only knows at run time.
create procedure p(out a int) language plpgsql as $$
begin
  call q(a);
end
$$;

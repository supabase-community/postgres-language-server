-- Rows and queries of the declared columns, NULL, and results without a known shape.
-- expect_no_diagnostics
create table typecheck_items_v (id bigint, name text);

create function typecheck_ret_v1(n bigint) returns typecheck_items_v language plpgsql as $$
declare
  r typecheck_items_v;
begin
  if n = 0 then
    return null;
  end if;
  if n = 1 then
    return (n, 'a'::text);
  end if;
  if n = 2 then
    return row(n, 'a'::text);
  end if;
  select * into r from typecheck_items_v;
  return r;
end
$$;

create function typecheck_ret_v2() returns setof typecheck_items_v language plpgsql as $$
declare
  r typecheck_items_v;
begin
  return query select * from typecheck_items_v;
  return query select id, name from typecheck_items_v;
  return query select 1::bigint, 'a';
  for r in select * from typecheck_items_v loop
    return next r;
  end loop;
  return next (1::bigint, 'b'::text);
  return next null;
  return;
end
$$;

create function typecheck_ret_v3() returns setof int language plpgsql as $$
begin
  return query select 1;
  return next 1;
end
$$;

create function typecheck_ret_v4(out a int, out b text) returns setof record language plpgsql as $$
begin
  a := 1;
  b := 'x';
  return next;
  return query select 1, 'x'::text;
end
$$;

create function typecheck_ret_v5() returns setof record language plpgsql as $$
begin
  return query select 1, 2, 3;
end
$$;

create function typecheck_ret_v6() returns int language plpgsql as $$
begin
  return 1;
end
$$;

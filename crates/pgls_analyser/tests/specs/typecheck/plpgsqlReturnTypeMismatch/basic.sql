-- Values, rows and queries that don't match the declared result of the function.
create table typecheck_items (id bigint, name text);

create function typecheck_ret_row(n int) returns typecheck_items language plpgsql as $$
begin
  if n = 0 then
    -- expect_lint/plpgsqlReturnTypeMismatch
    return n;
  end if;
  if n = 1 then
    -- expect_lint/plpgsqlReturnTypeMismatch
    return 42;
  end if;
  begin
    -- expect_lint/plpgsqlReturnTypeMismatch
    return (1::bigint, 'a'::text, 3);
  exception when others then
    -- expect_lint/plpgsqlReturnTypeMismatch
    return (1, 'a'::text);
  end;
end
$$;

create function typecheck_ret_setof(n int) returns setof typecheck_items language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query select id from typecheck_items;
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query select n, name from typecheck_items;
  -- expect_lint/plpgsqlReturnTypeMismatch
  return next n;
  -- expect_lint/plpgsqlReturnTypeMismatch
  return next 'x'::text;
end
$$;

create function typecheck_ret_table() returns table (a int, b text) language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query select 1, 2;
end
$$;

create function typecheck_ret_scalar_query() returns setof bigint language plpgsql as $$
begin
  -- expect_lint/plpgsqlReturnTypeMismatch
  return query select 1;
end
$$;

-- expect_lint/plpgsqlReturnTypeMismatch
create function typecheck_ret_quoted() returns typecheck_items language plpgsql as '
begin
  return ''x''::text;
end';

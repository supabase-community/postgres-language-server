-- catalog: builtin
create table users (id int, name text, created_at timestamptz);

-- expect_lint/preferLowerVolatility
create function user_name(user_id int) returns text language plpgsql as $$
begin
  return (select name from users where id = user_id);
end $$;

-- Nested blocks, exception handlers, loops, defaults and errors.
-- expect_lint/preferLowerVolatility
create function recent_names(since interval) returns setof text volatile language plpgsql as $$
declare
  cutoff timestamptz := now() - since;
  r record;
begin
  if since < interval '0' then
    raise exception 'negative interval %', since;
  end if;
  begin
    for r in select name from users u where u.created_at > cutoff order by u.id loop
      return next upper(r.name);
    end loop;
  exception when others then
    return next 'error';
  end;
end $$;

-- A body in quotes.
-- expect_lint/preferLowerVolatility
create function user_count() returns bigint language plpgsql as 'begin return (select count(*) from users); end';

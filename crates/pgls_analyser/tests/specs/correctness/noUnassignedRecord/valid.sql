-- Records that something assigns, whose fields aren't used, or of a composite type.
-- expect_no_diagnostics
create table unassigned_items (id int, name text);

create procedure unassigned_fill(inout r record) language plpgsql as $$
begin
  select 1 as id into r;
end
$$;

create function unassigned_valid(p unassigned_items) returns text language plpgsql as $$
declare
  a record;
  b record;
  c record;
  d record;
  e record;
  f record;
  g record;
  h record := row(1);
  typed unassigned_items;
  unused record;
  cur cursor for select * from unassigned_items;
begin
  select * into a from unassigned_items;
  b := row(1, 'x');
  for c in select * from unassigned_items loop
    null;
  end loop;
  execute 'select 1 as id' into d;
  open cur;
  fetch cur into e;
  close cur;
  for f in execute 'select 1 as id' loop
    null;
  end loop;
  call unassigned_fill(g);
  return a.name || b.f1 || c.id || d.id || e.id || f.id || g.id || h.f1 || typed.name || p.name;
end
$$;

create function unassigned_trigger() returns trigger language plpgsql as $$
begin
  return new;
end
$$;

-- Records assigned before their fields are used on some path, or on every path.
create function unassigned_paths(n int) returns int language plpgsql as $$
declare
  a record;
  b record;
  c record;
  d record;
  total int := 0;
begin
  -- Assigned on some paths: the read may come after the assignment.
  if n > 0 then
    select n as id into a;
  end if;
  total := total + a.id;
  -- The variable of a loop over a query, which assigns it, also when there is no row.
  for b in select 1 as id loop
    total := total + b.id;
  end loop;
  total := total + b.id;
  -- An assignment in an earlier run of the loop.
  for i in 1..n loop
    if i > 1 then
      total := total + c.id;
    end if;
    select i as id into c;
  end loop;
  -- `d.id` is the variable `id` of the block labelled `d`.
  <<d>>
  declare
    id int := 1;
  begin
    total := total + d.id;
  end;
  select total as id into d;
  return total + d.id;
end
$$;

-- Defaults that read a field of a record assigned before their block, `RETURN NEXT` of an
-- assigned record or of a composite variable, and `NULL` assigned to a composite variable, or
-- on some paths, or before a new row.
create function unassigned_returned(p unassigned_items) returns setof unassigned_items language plpgsql as $$
declare
  r record;
  typed unassigned_items;
  n int := p.id;
  t text := typed.name;
begin
  select n as id, t as name into r;
  declare
    x int := r.id;
  begin
    return next r;
  end;
  -- The default reads the outer `r`: the inner one is declared after it.
  declare
    y int := r.id;
    r record;
  begin
    select y as id into r;
  end;
  for r in select * from unassigned_items loop
    return next r;
  end loop;
  typed := null;
  return next typed;
  typed.id := 1;
  if p.id > 0 then
    r := null;
  end if;
  return next r;
  r := null;
  select 2 as id, 'y' as name into r;
  return next r;
end
$$;

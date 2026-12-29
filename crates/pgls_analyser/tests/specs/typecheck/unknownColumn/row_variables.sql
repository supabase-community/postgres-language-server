-- Fields of variables of a composite type or of a table's %ROWTYPE. Those of `record` aren't known.
create table items (id int8, label text);
create type pair as (a int, b int);

create function item_label(item_id int8) returns text language plpgsql as $$
declare
  it items;
  u items%rowtype;
  p pair;
  r record;
begin
  select * into it from items where id = item_id;
  select * into u from items where id = item_id;
  -- expect_lint/unknownColumn
  if it.lable is null then
    return null;
  end if;
  -- expect_lint/unknownColumn
  perform u.nope;
  -- expect_lint/unknownColumn
  return p.c::text || r.anything || it.label || u.ctid::text;
end $$;

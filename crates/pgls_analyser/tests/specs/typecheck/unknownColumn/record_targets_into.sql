-- Fields that records of a known row type don't have, as targets of INTO, alone or in a
-- list, also of NEW and OLD.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table items (id int8, label text);
create type pair as (a int, b int);

create function into_fields() returns void language plpgsql as $$
declare
  it items;
  u items%rowtype;
  p pair;
begin
  select 1 into it.nope;
  select 1, 2 into u.id, u.nope;
  select 1, 2 into p.a, p.b;
  execute 'select 1' into p.c;
end $$;

create function orders_touch() returns trigger language plpgsql as $$
begin
  select 'x' into new.lable;
  return new;
end $$;
create trigger orders_touch before update on items for each row execute function orders_touch();

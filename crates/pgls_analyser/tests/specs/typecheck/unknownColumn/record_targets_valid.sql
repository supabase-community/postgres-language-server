-- expect_no_diagnostics
create table items (id int8, label text);
create type pair as (a int, b int);

-- Fields of records whose type isn't known: `record`, and types the catalog doesn't have.
create function set_fields(x unknown_type) returns void language plpgsql as $$
declare
  r record;
  m missing_table%rowtype;
  n missing_type;
  o other_schema.missing_type;
begin
  r.anything := 1;
  select 1 into r.anything;
  m.anything := 1;
  n.anything := 1;
  o.anything := 1;
  x.anything := 1;
end $$;

-- Fields that exist.
create function set_known_fields(it items) returns void language plpgsql as $$
declare
  p pair;
  u items%rowtype;
begin
  it.label := 'x';
  p.a := 1;
  select 1, 'x' into u.id, u.label;
end $$;

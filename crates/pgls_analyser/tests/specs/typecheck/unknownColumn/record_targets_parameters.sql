-- Fields that a parameter of a composite type, or of a domain over one, doesn't have, as
-- targets of assignments.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table items (id int8, label text);
create type pair as (a int, b int);
create domain checked_pair as pair check ((value).a < (value).b);

create function set_fields(it items, c checked_pair) returns void language plpgsql as $$
begin
  it.nope := 1;
  it.label := 'x';
  c.c := 1;
end $$;

-- The only parameter.
create function set_field(p public.pair) returns void language plpgsql as $$
begin
  p.c := 1;
end $$;

-- Fields that a variable of a composite type doesn't have, as targets of assignments.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table items (id int8, label text);
create type pair as (a int, b int);

create function set_fields() returns void language plpgsql as $$
declare
  it items;
  p pair;
begin
  it.lable := 'x';
  it.label := 'x';
  p.c := 1;
  p.a := 1;
end $$;

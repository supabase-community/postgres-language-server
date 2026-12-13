-- Fields that a %ROWTYPE variable doesn't have, as targets of assignments.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create table items (id int8, label text);

create function set_fields() returns void language plpgsql as $$
declare
  u items%rowtype;
  q public.items%rowtype;
begin
  u.nope := 1;
  u.id := 1;
  q.lable := 'x';
end $$;

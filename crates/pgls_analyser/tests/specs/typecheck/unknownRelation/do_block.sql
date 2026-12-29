-- A DO block runs its body in place: its statements see the catalog from before it, with the
-- changes of the statements of the body before them, but not the statements after it.
do $$
begin
  create table scratch (id int8);
  insert into scratch values (1);
  -- expect_lint/unknownRelation
  insert into created_later values (1);
end $$;

create table created_later (id int8);

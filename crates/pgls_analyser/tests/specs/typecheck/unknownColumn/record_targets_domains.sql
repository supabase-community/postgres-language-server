-- Fields that a variable of a domain over a composite type doesn't have, as targets of
-- assignments. Its fields are those of the composite type.
-- expect_lint/unknownColumn
-- expect_lint/unknownColumn
create type pair as (a int, b int);
create domain checked_pair as pair check ((value).a < (value).b);
create domain rechecked_pair as checked_pair;

create function set_fields() returns void language plpgsql as $$
declare
  c checked_pair;
  r rechecked_pair;
begin
  c.c := 1;
  c.a := 1;
  r.z := 1;
end $$;

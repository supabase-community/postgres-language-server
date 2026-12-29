-- Variables and fields named with the label of their block, through an alias, and fields of
-- composite parameters and their aliases have their types.
create table orders (id int, total numeric, created date);
create function order_check(p orders) returns int language plpgsql as $$
<<top>>
declare
  o orders;
  d date := current_date;
  pa alias for p;
  n int;
begin
  select * into o from orders limit 1;
  declare d int; o int; begin
    -- expect_lint/assignmentTypeMismatch
    n := top.d;
    -- expect_lint/assignmentTypeMismatch
    n := top.o.created;
    -- expect_lint/assignmentTypeMismatch
    n := p.created;
    -- expect_lint/assignmentTypeMismatch
    n := pa.created;
    n := top.o.id + p.id + pa.id;
  end;
  return n;
end
$$;

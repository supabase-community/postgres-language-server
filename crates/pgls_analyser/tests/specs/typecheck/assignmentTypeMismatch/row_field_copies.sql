-- Fields of variables declared `x%TYPE` of a row variable, and of domains over composite types,
-- have the types of the columns.
create table orders (id int, total numeric, created date);
create domain order_row as orders;
create function order_check(o orders) returns int language plpgsql as $$
declare
  c o%type;
  d order_row;
  n int;
begin
  c := o;
  d := o;
  -- expect_lint/assignmentTypeMismatch
  n := c.created;
  -- expect_lint/assignmentTypeMismatch
  n := d.created;
  return n;
end
$$;

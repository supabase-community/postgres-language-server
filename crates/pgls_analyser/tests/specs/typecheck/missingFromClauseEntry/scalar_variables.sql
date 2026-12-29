-- PL/pgSQL skips a scalar variable or parameter that more names follow, so `n.id` and `p.id`
-- need a FROM item named `n` or `p`. A record of that name in an enclosing block, a FROM item
-- or a label is fine.
create table items (id int8, label text);
create function item_ids(p int) returns int8 language plpgsql as $$
<<blk>>
declare
  it items;
  n int := 1;
begin
  -- expect_lint/missingFromClauseEntry
  perform n.id;
  -- expect_lint/missingFromClauseEntry
  perform p.id;
  perform n.id from items n;
  declare it int; begin perform it.id, blk.n; end;
  return 1;
end
$$;
-- A SQL function reads `p.id` as a field of `p`, and raises another error.
create function item_id(p int) returns int8 language sql as $$ select p.id $$;

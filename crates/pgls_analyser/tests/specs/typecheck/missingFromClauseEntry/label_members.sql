-- A label qualifies the variables of its block, and the function's name its parameters. If the
-- block has no variable of that name, and no FROM item, column or record is named like the
-- label, `label.x` names nothing.
create table items (id int8, label text);
create function label_members(p int) returns int language plpgsql as $$
<<top>>
declare
  x int := 1;
  r items;
begin
  <<sub>>
  declare
    y int := 2;
  begin
    -- expect_lint/missingFromClauseEntry
    perform sub.x;
    -- expect_lint/missingFromClauseEntry
    perform label_members.x;
    perform sub.y, top.x, top.r, label_members.p;
    perform sub.id from items sub;
    declare sub items; begin perform sub.id; end;
    <<r>> begin perform r.id; end;
  end;
  <<dup>> declare z int; begin <<dup>> begin perform dup.z; end; end;
  <<l>> for i in 1..2 loop
    -- expect_lint/missingFromClauseEntry
    perform l.j;
    perform l.i;
  end loop;
  return 1;
exception when others then
  raise notice '% %', top.sqlstate, top.sqlerrm;
  return 0;
end
$$;

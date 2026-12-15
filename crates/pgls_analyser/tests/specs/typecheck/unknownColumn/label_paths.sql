-- Fields of records named with the label of their block, through an alias, and of composite
-- parameters and their aliases.
create table items (id int8, label text);

create function item_label(p items) returns text language plpgsql as $$
<<top>>
declare
  it items;
  a alias for it;
  pa alias for p;
begin
  select * into it from items limit 1;
  declare it int := 1; begin
    -- expect_lint/unknownColumn
    perform top.it.lable;
    -- expect_lint/unknownColumn
    perform top.a.lable;
    -- expect_lint/unknownColumn
    perform item_label.p.lable;
    -- expect_lint/unknownColumn
    perform pa.lable;
    return top.it.label || top.a.label || item_label.p.label || pa.label || p.label;
  end;
end $$;

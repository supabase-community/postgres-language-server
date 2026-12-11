-- Fields of variables declared `x%TYPE` of a row variable, and of domains over composite types.
create table items (id int8, label text);
create domain item_row as items;

create function item_label(item_id int8) returns text language plpgsql as $$
declare
  it items;
  cp it%type;
  d item_row;
begin
  select * into it from items where id = item_id;
  cp := it;
  d := it;
  -- expect_lint/unknownColumn
  perform cp.lable;
  -- expect_lint/unknownColumn
  perform d.lable;
  return cp.label || d.label;
end $$;

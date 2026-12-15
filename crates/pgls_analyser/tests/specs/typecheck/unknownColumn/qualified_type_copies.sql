-- Variables declared `label.x%TYPE` or `function.param%TYPE` of a row have its fields.
create table items (id int8, label text);

create function item_label(p items) returns text language plpgsql as $$
<<top>>
declare
  it items;
begin
  declare
    it int;
    c1 top.it%type;
    c2 item_label.p%type;
  begin
    c1 := p;
    c2 := p;
    -- expect_lint/unknownColumn
    perform c1.lable;
    -- expect_lint/unknownColumn
    perform c2.lable;
    return c1.label || c2.label;
  end;
end $$;

-- A variable of a table's %ROWTYPE whose fields the body assigns is a row of the table.
create table items (id int, label text);
create table tags (id int8, label text);

create function item_of_tag(tag_id int8) returns items language plpgsql as $$
declare
  t tags%rowtype;
begin
  t.id := tag_id;
  t.label := 'tag';
  -- expect_lint/plpgsqlReturnTypeMismatch
  return t;
end
$$;

create function same_item(item_id int) returns items language plpgsql as $$
declare
  i items%rowtype;
begin
  i.id := item_id;
  return i;
end
$$;

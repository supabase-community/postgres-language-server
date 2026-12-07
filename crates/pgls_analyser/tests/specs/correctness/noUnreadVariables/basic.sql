-- expect_lint/noUnreadVariables
create function archive(id int) returns void language plpgsql as $$
declare
  moved int;
begin
  delete from items where items.id = archive.id;
  get diagnostics moved = row_count;
end
$$;

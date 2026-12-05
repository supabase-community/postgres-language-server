-- expect_lint/requireReturn
create function touch(item int) returns timestamptz language plpgsql as $$
begin
  update items set updated_at = now() where id = item;
end
$$;

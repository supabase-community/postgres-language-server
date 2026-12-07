-- expect_lint/noUnreadParameters
create function next_id(step int) returns int language plpgsql as $$
begin
  step := 1;
  return nextval('ids') + 1;
end
$$;

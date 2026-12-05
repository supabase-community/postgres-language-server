-- expect_lint/requireReturn
create function sign_of(a int) returns int language plpgsql as $$
begin
  if a > 0 then
    return 1;
  elsif a < 0 then
    return -1;
  end if;
end
$$;

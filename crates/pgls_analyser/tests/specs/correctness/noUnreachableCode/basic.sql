-- expect_lint/noUnreachableCode
create function sign_of(a int) returns int language plpgsql as $$
begin
  if a >= 0 then
    return 1;
  else
    return -1;
  end if;
  return 0;
end
$$;

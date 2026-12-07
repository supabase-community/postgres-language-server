-- expect_lint/noUnassignedOutParameters
create function split_name(full_name text, out first_name text, out last_name text)
language plpgsql as $$
begin
  first_name := split_part(full_name, ' ', 1);
end
$$;

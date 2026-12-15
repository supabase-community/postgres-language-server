-- expect_lint/noUnusedParameters
create function full_name(first_name text, last_name text) returns text language plpgsql as $$
begin
  return first_name || ' ' || first_name;
end
$$;

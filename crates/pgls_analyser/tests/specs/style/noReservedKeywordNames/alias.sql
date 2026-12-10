-- expect_lint/noReservedKeywordNames
-- A name that ALIAS FOR declares.
create function greet(text) returns text language plpgsql as $$
declare
  "user" alias for $1;
begin
  return 'hello ' || "user";
end
$$;

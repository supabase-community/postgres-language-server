-- expect_lint/noReservedKeywordNames
create function greet() returns text language plpgsql as $$
declare
  user text := 'alice';
begin
  return 'hello ' || user;
end
$$;

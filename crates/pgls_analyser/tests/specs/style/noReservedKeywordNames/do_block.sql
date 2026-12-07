-- expect_lint/noReservedKeywordNames
-- expect_lint/noReservedKeywordNames
do $$
<<user>>
declare
  limit int := 10;
begin
  null;
end
$$;

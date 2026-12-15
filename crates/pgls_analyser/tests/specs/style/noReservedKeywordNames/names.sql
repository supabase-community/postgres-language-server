-- expect_lint/noReservedKeywordNames
-- expect_lint/noReservedKeywordNames
-- expect_lint/noReservedKeywordNames
-- expect_lint/noReservedKeywordNames
-- expect_lint/noReservedKeywordNames
-- expect_lint/noReservedKeywordNames
-- expect_lint/noReservedKeywordNames
-- Parameters, variables of blocks and loops, and labels of the function's block, of nested
-- blocks and of loops. outer and left name types or functions, the others are reserved.
create function f("user" int, out "order" int) language plpgsql as $$
<<outer>>
declare
  "table" int;
begin
  <<left>>
  declare
    x int;
  begin
    for "select" in 1..2 loop
      null;
    end loop;
  exception when others then
    <<left>> loop exit; end loop;
  end;
end
$$;

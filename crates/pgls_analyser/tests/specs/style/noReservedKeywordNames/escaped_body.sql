-- expect_lint/noReservedKeywordNames
create function f() returns int language plpgsql as 'declare "order" int := 1; begin return "order"; end';

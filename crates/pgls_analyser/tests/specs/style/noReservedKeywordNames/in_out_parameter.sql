-- expect_lint/noReservedKeywordNames
create function g(in out "select" int) language plpgsql as $$ begin "select" := 1; end $$;

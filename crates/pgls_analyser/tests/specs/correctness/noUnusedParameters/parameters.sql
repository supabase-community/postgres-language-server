-- expect_lint/noUnusedParameters
-- expect_lint/noUnusedParameters
-- expect_lint/noUnusedParameters
-- expect_lint/noUnusedParameters
-- Named, unnamed and array parameters, in procedures and quoted bodies. (libpg_query can't compile
-- a VARIADIC parameter without the catalog, so such functions aren't analysed.)
create function f(a int, int, d int[]) returns int language plpgsql as $$
begin
  return 1;
end
$$;

create procedure p(a int) language plpgsql as 'begin null; end';

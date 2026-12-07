-- expect_lint/noCopyClientInFunction
-- expect_lint/noCopyClientInFunction
-- expect_lint/noCopyClientInFunction
-- expect_lint/noCopyClientInFunction
create function f() returns void language plpgsql as $$
begin
  copy t from stdin;
  if true then
    copy (select * from t) to stdout with (format csv);
  end if;
exception when others then
  copy t to stdout;
end
$$;

do $$
begin
  copy t (a, b) from stdin;
end
$$;

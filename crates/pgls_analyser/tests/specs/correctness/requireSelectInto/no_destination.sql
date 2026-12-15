-- expect_lint/requireSelectInto
-- expect_lint/requireSelectInto
-- expect_lint/requireSelectInto
-- expect_lint/requireSelectInto
-- expect_lint/requireSelectInto
-- expect_lint/requireSelectInto
-- expect_lint/requireSelectInto
create function f(a int) returns void language plpgsql as $$
begin
  select a + 1;
  if a > 0 then
    with x as (select a) select * from x;
  end if;
  values (1);
  insert into t values (a) returning a;
  explain select 1;
exception when others then
  delete from t where id = a returning *;
end
$$;

create function g() returns void language plpgsql as 'begin select 1; end';

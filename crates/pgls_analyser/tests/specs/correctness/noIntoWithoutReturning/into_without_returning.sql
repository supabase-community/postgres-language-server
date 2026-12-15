-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
-- expect_lint/noIntoWithoutReturning
create function f(a int) returns int language plpgsql as $$
declare
  x int;
begin
  insert into t values (a) into x;
  if a > 0 then
    update t set id = a into x;
  end if;
  begin
    delete from t into x where id = a;
  exception when others then
    null;
  end;
  return x;
end
$$;

do $$
declare
  x int;
begin
  update t set id = 1 into x;
end
$$;

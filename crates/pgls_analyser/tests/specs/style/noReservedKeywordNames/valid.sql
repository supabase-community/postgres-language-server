-- expect_no_diagnostics
-- Unreserved keywords and those that can name columns, names that differ from a keyword in case,
-- and a SQL function's parameters.
create function f(name text, "User" int) returns int language plpgsql as $$
<<main>>
declare
  value int;
  position int;
  year int;
begin
  <<between>> loop exit; end loop;
  return 1;
end
$$;

create function g("user" int) returns int language sql as $$ select 1 $$;

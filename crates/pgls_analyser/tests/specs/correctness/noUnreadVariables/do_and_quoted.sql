-- expect_lint/noUnreadVariables
-- expect_lint/noUnreadVariables
do $$
declare
  n int;
begin
  n := 1;
end
$$;

create function g() returns void language plpgsql as 'declare s text := ''x''; begin end';

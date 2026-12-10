-- The parameters of RAISE are expressions of the function too.
-- expect_lint/volatilityMismatch
-- expect_lint/volatilityMismatch
create table check_con_tbl (f1 int);
create function check_now() returns bool language plpgsql immutable as $$
begin
  raise notice 'now = %', now();
  return true;
end $$;
create function check_con_function(check_con_tbl) returns bool as $$
begin
  raise notice 'input = %', row_to_json($1);
  return $1.f1 > 0;
end $$ language plpgsql immutable;

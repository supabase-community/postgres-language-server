-- Postgres compiles and runs a DO block's body whatever check_function_bodies is.
set check_function_bodies to off;

do $$
begin
  -- expect_lint/unknownRelation
  insert into missing_table values (1);
end $$;

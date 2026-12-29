-- Postgres can't run VACUUM in a DO block.
-- expect_no_diagnostics
do $$
begin
  vacuum full books;
end $$;

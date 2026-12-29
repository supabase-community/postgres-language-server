-- Without a transaction, a DO block runs its body in a transaction of its own, which ends after
-- the body and releases the locks of its statements.
-- expect_no_diagnostics
-- section: up transaction:false queries:separate
do $$
begin
  alter table books add column isbn text;
end $$;
update books set isbn = 'x';

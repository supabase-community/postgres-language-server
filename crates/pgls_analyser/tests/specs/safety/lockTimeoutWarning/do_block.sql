-- The statements of a DO block run in its transaction, after those before them. Postgres can't
-- create an index concurrently in it.
do $$
begin
  -- expect_lint/lockTimeoutWarning
  create index authors_email_idx on authors (email);
end $$;

do $$
begin
  -- expect_lint/lockTimeoutWarning
  alter table authors add column email text;
  set local lock_timeout = '1s';
  alter table books add column isbn text;
end $$;

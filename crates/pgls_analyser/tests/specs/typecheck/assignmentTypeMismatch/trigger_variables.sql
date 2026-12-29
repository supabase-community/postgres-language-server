-- The variables that PL/pgSQL declares for triggers have fixed types: TG_NARGS is int4, TG_ARGV text[], TG_WHEN text.
create function typecheck_trigger_variables() returns trigger language plpgsql as $$
declare
  n int;
begin
  -- expect_lint/assignmentTypeMismatch
  tg_nargs := current_date;
  -- expect_lint/assignmentTypeMismatch
  n := tg_argv;
  -- expect_lint/assignmentTypeMismatch
  n := tg_when = 'BEFORE';
  return null;
end
$$;

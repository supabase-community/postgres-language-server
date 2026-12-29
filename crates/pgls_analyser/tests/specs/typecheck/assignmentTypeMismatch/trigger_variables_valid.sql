-- The variables that PL/pgSQL declares for triggers, assigned where their types convert.
-- expect_no_diagnostics
create function typecheck_trigger_variables_valid() returns trigger language plpgsql as $$
declare
  n int := tg_nargs;
  t text := tg_argv[0];
  r regclass := tg_relid::regclass;
  o oid := tg_relid;
  s name := tg_table_schema;
  q text := tg_table_schema || '.' || tg_table_name;
  args text[] := tg_argv;
begin
  n := tg_argv[1];
  t := tg_op || tg_when || tg_level || tg_name || tg_relname;
  tg_nargs := '3';
  return null;
end
$$;

create function typecheck_event_trigger_variables_valid() returns event_trigger language plpgsql as $$
declare
  t text := tg_event;
begin
  t := tg_tag;
end
$$;

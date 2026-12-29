-- The variables that PL/pgSQL declares for triggers have fixed types: TG_OP is text, TG_NARGS int4, TG_TAG text.
create function typecheck_trigger_operators() returns trigger language plpgsql as $$
begin
  -- expect_lint/operatorTypeMismatch
  if tg_op = 1 then
    return null;
  end if;
  -- expect_lint/operatorTypeMismatch
  perform tg_nargs = current_date;
  return null;
end
$$;

create function typecheck_event_trigger_operators() returns event_trigger language plpgsql as $$
begin
  -- expect_lint/operatorTypeMismatch
  perform tg_tag + 1;
end
$$;

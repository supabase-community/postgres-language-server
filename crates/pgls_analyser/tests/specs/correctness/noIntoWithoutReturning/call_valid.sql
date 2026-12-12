-- expect_no_diagnostics
create procedure with_out(out total int) language plpgsql as $$ begin total := 1; end $$;
create procedure with_inout(inout total int) language plpgsql as $$ begin total := total + 1; end $$;
create procedure mixed() language sql as $$ select 1 $$;
create procedure mixed(out total int) language plpgsql as $$ begin total := 1; end $$;
create procedure either_kind() language sql as $$ select 1 $$;
create function either_kind(n int) returns int language sql as $$ select n $$;
create function f() returns setof record language plpgsql as $$
declare
  r record;
  c refcursor;
begin
  -- A procedure with output parameters returns a row of them.
  open c for call with_out(null);
  for r in execute 'call with_inout(1)' loop
    null;
  end loop;
  return query call with_inout(1);
  -- Which overload the call selects isn't checked: one has output parameters.
  open c for call mixed();
  -- A function of the same name, which the call may select and then rejects.
  open c for call either_kind();
  -- A procedure that isn't known.
  open c for execute 'call missing()';
  -- Without INTO, EXECUTE runs any statement.
  execute 'call mixed()';
end
$$;

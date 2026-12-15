-- expect_no_diagnostics
create procedure double_it(inout x int) language plpgsql as $$
begin
  x := x * 2;
end
$$;

create procedure show_it(x int) language plpgsql as $$
begin
  raise notice '%', x;
end
$$;

create procedure run() language plpgsql as $$
declare
  base constant int := 21;
  result int := base;
begin
  -- An input parameter isn't assigned.
  call show_it(base);
  call double_it(result);
  declare
    -- A variable of an inner block hides the constant.
    base int := 1;
  begin
    call double_it(base);
  end;
  -- A procedure the catalog doesn't know isn't reported.
  call unknown_procedure(base);
end
$$;

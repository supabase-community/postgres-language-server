-- expect_no_diagnostics
create function f(a int) returns int language plpgsql as $$
begin
  return 10 / a;
exception
  when division_by_zero then
    raise;
  when others then
    -- At any depth in the handler.
    if a > 0 then
      loop
        begin
          raise;
        exception when others then
          raise;
        end;
      end loop;
    end if;
end
$$;

-- With a condition, a message or options, RAISE raises an error of its own.
create function g(a int) returns void language plpgsql as $$
begin
  raise division_by_zero;
  raise 'a is %', a;
  raise exception using message = 'a is negative';
  raise notice 'done';
end
$$;

do $$
begin
  perform 1 / 0;
exception when others then
  raise;
end
$$;

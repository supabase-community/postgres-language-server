-- expect_lint/noReraiseOutsideHandler
-- expect_lint/noReraiseOutsideHandler
-- expect_lint/noReraiseOutsideHandler
-- expect_lint/noReraiseOutsideHandler
-- expect_lint/noReraiseOutsideHandler
-- expect_lint/noReraiseOutsideHandler
create function f(a int) returns void language plpgsql as $$
begin
  if a < 0 then
    raise;
  end if;
  loop
    begin
      raise;
    end;
  end loop;
end
$$;

-- The body of a block with handlers isn't in a handler.
create procedure p() language plpgsql as $$
begin
  raise;
exception when others then
  null;
end
$$;

-- After the handler, the error isn't being handled anymore.
create function g() returns void language plpgsql as $$
begin
  begin
    perform 1 / 0;
  exception when division_by_zero then
    null;
  end;
  raise;
end
$$;

do $$
begin
  raise;
end
$$;

create function h() returns void language plpgsql as 'begin raise; end';

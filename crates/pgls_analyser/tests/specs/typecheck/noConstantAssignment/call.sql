-- expect_lint/noConstantAssignment
-- expect_lint/noConstantAssignment
-- expect_lint/noConstantAssignment
create procedure double_it(inout x int) language plpgsql as $$
begin
  x := x * 2;
end
$$;

create procedure split(a int, out b int, out c int) language plpgsql as $$
begin
  b := a / 2;
  c := a - b;
end
$$;

create procedure run() language plpgsql as $$
declare
  base constant int := 21;
  half int;
begin
  call double_it(base);
  begin
    call split(base, half, base);
  exception when others then
    call split(1, c => base, b => half);
  end;
end
$$;
